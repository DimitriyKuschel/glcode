//! The Agent Team window: the team (agents with a role, CLI, model, effort and access, kept in
//! the user's settings) and the project's kanban board. The lead turns a goal into tasks;
//! developers implement them in parallel, each in its own worktree on `glcode/task/<key>`
//! branched from the team branch `glcode/team`; a reviewer checks each change read-only; GLCode
//! commits the work and merges approved tasks into the team branch, which the user merges into
//! their own branch when they are satisfied. Agents run through `glcode_core::agent_run`; the
//! rules (who takes which task, the prompts) live in `glcode_core::agent_team`.
//!
//! A task is busy while an agent runs on it or while GLCode works on it between runs
//! ([`Phase`]: worktree, commit, diff, merge); busy tasks are neither scheduled again nor
//! edited. Git operations on the team branch run one at a time ([`TEAM_GIT`]).
//!
//! Closing the window hides it: the team keeps working. GLCode's exit or a project switch
//! stops every agent.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{mpsc, Mutex};
use std::time::Duration;

use glcode_core::agent_run::{self, Access, AgentEvent, AgentRun, Effort, RunOutcome, RunSpec};
use glcode_core::agent_team::{
    can_review, next_assignments, parse_plan, parse_review, pick_reviewer, plan_prompt,
    review_prompt, work_prompt, Board, BoardStore, Role, Task, TaskStatus, TeamAgent, Verdict,
};
use glcode_core::agents::HarnessKind;
use glcode_vcs::GitRepo;
use gtk::prelude::*;

use super::style::{add_class, set_class};
use super::App;

/// The branch approved tasks are merged into.
const TEAM_BRANCH: &str = "glcode/team";
/// Failed runs or merges of a task before it is marked failed.
const MAX_ATTEMPTS: u32 = 2;
/// Review rounds that may send a task back before it is marked failed.
const MAX_REVIEW_ROUNDS: u32 = 3;
/// Lines of a run's activity kept for the task's details.
const MAX_LOG_LINES: usize = 300;
/// Author of GLCode's own notes on a task.
const GLCODE: &str = "GLCode";

/// Serializes git operations that touch the team branch or its worktree (branch creation,
/// fast-forward, worktree add, merges), which run on worker threads.
static TEAM_GIT: Mutex<()> = Mutex::new(());

thread_local! {
    static WINDOW: RefCell<Option<Rc<TeamWindow>>> = const { RefCell::new(None) };
}

/// What an agent is running.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Job {
    Plan,
    Work(String),
    Review(String),
}

impl Job {
    fn task(&self) -> Option<&str> {
        match self {
            Job::Plan => None,
            Job::Work(k) | Job::Review(k) => Some(k),
        }
    }
}

/// What GLCode does with a task between agent runs, off the UI thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Worktree,
    Commit,
    Diff,
    Merge,
}

impl Phase {
    fn label_key(self) -> &'static str {
        match self {
            Phase::Worktree => "team-phase-worktree",
            Phase::Commit => "team-phase-commit",
            Phase::Diff => "team-phase-diff",
            Phase::Merge => "team-phase-merge",
        }
    }
}

struct ActiveRun {
    run: AgentRun,
    job: Job,
    /// What the agent is doing now.
    activity: String,
}

pub(crate) struct TeamWindow {
    root: PathBuf,
    store: Option<BoardStore>,
    board: RefCell<Board>,
    window: gtk::Window,
    goal_entry: gtk::Entry,
    plan_btn: gtk::Button,
    run_btn: gtk::Button,
    stop_btn: gtk::Button,
    merge_btn: gtk::Button,
    starter_btn: gtk::Button,
    status_lbl: gtk::Label,
    roster: gtk::ListBox,
    columns: Vec<(TaskStatus, gtk::Label, gtk::Box)>,
    /// Activity labels of the shown cards and roster rows, updated by events.
    card_activity: RefCell<HashMap<String, gtk::Label>>,
    agent_activity: RefCell<HashMap<String, gtk::Label>>,
    /// The team takes new tasks (Start) or only finishes running ones (Pause).
    active: Cell<bool>,
    /// Running agents by agent id.
    runs: RefCell<HashMap<String, ActiveRun>>,
    /// Agents held for a job whose worktree or diff is being prepared.
    reserved: RefCell<HashSet<String>>,
    /// Tasks GLCode works on between runs, by key.
    phases: RefCell<HashMap<String, Phase>>,
    /// Merge Team Branch is running.
    merging_team: Cell<bool>,
    /// Recent activity of each task's runs, for its details.
    logs: RefCell<HashMap<String, Vec<String>>>,
}

fn current() -> Option<Rc<TeamWindow>> {
    WINDOW.with(|w| w.borrow().clone())
}

fn now_label(app: &App, key: &str) -> String {
    app.state.borrow().l10n.t(key)
}

fn team(app: &App) -> Vec<TeamAgent> {
    app.state.borrow().settings.ai.team.clone()
}

/// Opens the window for the current project, or brings it forward.
pub(crate) fn open(app: &Rc<App>) {
    let root = app.state.borrow().workspace_root.clone();
    if let Some(w) = current() {
        if w.root == root {
            w.window.present();
            return;
        }
        // The window belongs to the project the IDE left.
        shutdown();
    }
    let w = Rc::new(TeamWindow::new(app, root));
    WINDOW.with(|cell| *cell.borrow_mut() = Some(Rc::clone(&w)));
    w.connect(app);
    w.refresh(app);
    w.window.show_all();
}

/// Stops every agent at once and saves the board: GLCode exits or leaves the project. Tasks
/// that were being worked on go back to To do.
pub(crate) fn shutdown() {
    let Some(w) = WINDOW.with(|cell| cell.borrow_mut().take()) else {
        return;
    };
    w.active.set(false);
    for (_, active) in w.runs.borrow_mut().drain() {
        active.run.terminate();
    }
    w.board
        .borrow_mut()
        .requeue_interrupted("Stopped: GLCode closed or left the project.");
    w.save();
    // SAFETY: the window is not used after this; GTK owns no other reference we keep.
    unsafe { w.window.destroy() };
}

trait Requeue {
    fn requeue_interrupted(&mut self, why: &str) -> bool;
}

impl Requeue for Board {
    /// Tasks left in progress (their run or worktree preparation ended with GLCode) go back
    /// to To do; true if there were any.
    fn requeue_interrupted(&mut self, why: &str) -> bool {
        let mut any = false;
        for t in &mut self.tasks {
            if t.status == TaskStatus::InProgress {
                t.status = TaskStatus::Todo;
                t.note(GLCODE, why);
                any = true;
            }
        }
        any
    }
}

impl TeamWindow {
    fn new(app: &Rc<App>, root: PathBuf) -> Self {
        let store = glcode_common::paths::data_dir().map(|d| BoardStore::for_project(&d, &root));
        let mut board = store.as_ref().map(BoardStore::load).unwrap_or_default();
        let requeued = board.requeue_interrupted("Interrupted: GLCode was closed while it ran.");

        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        let project = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        window.set_title(&app.t_args("team-window-title", &[("project", &project)]));
        window.set_default_size(1280, 780);
        add_class(&window, "glc-team-window");

        // Goal and controls.
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&top, "glc-subbar");
        let goal_entry = gtk::Entry::new();
        goal_entry.set_text(&board.goal);
        goal_entry.set_placeholder_text(Some(&app.t("team-goal-placeholder")));
        let plan_btn = gtk::Button::with_label(&app.t("team-plan"));
        let add_task_btn = gtk::Button::with_label(&app.t("team-add-task"));
        let run_btn = gtk::Button::with_label(&app.t("team-start"));
        add_class(&run_btn, "glc-primary");
        let stop_btn = gtk::Button::with_label(&app.t("team-stop-all"));
        let merge_btn = gtk::Button::with_label(&app.t("team-merge"));
        merge_btn.set_tooltip_text(Some(&app.t("team-merge-tip")));
        for b in [&plan_btn, &add_task_btn, &stop_btn, &merge_btn] {
            add_class(b, "glc-btn-sm");
        }
        for b in [&plan_btn, &add_task_btn, &run_btn, &stop_btn, &merge_btn] {
            b.set_can_focus(false);
        }
        top.pack_start(&goal_entry, true, true, 0);
        top.pack_start(&plan_btn, false, false, 0);
        top.pack_start(&add_task_btn, false, false, 0);
        top.pack_start(&run_btn, false, false, 0);
        top.pack_start(&stop_btn, false, false, 0);
        top.pack_end(&merge_btn, false, false, 0);

        let status_lbl = gtk::Label::new(None);
        status_lbl.set_xalign(0.0);
        status_lbl.set_ellipsize(pango::EllipsizeMode::End);
        status_lbl.set_margin_start(10);
        add_class(&status_lbl, "glc-dim");

        // Team on the left.
        let left = gtk::Box::new(gtk::Orientation::Vertical, 4);
        left.set_size_request(250, -1);
        let team_hdr = gtk::Label::new(Some(&app.t("team-roster").to_uppercase()));
        team_hdr.set_xalign(0.0);
        team_hdr.set_margin_start(10);
        team_hdr.set_margin_top(6);
        add_class(&team_hdr, "glc-section-title");
        let roster = gtk::ListBox::new();
        roster.set_selection_mode(gtk::SelectionMode::None);
        let roster_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        roster_sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        roster_sw.add(&roster);
        let roster_btns = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        roster_btns.set_margin_start(8);
        roster_btns.set_margin_end(8);
        roster_btns.set_margin_bottom(8);
        let add_agent_btn = gtk::Button::with_label(&app.t("team-add-agent"));
        let starter_btn = gtk::Button::with_label(&app.t("team-starter"));
        starter_btn.set_tooltip_text(Some(&app.t("team-starter-tip")));
        for b in [&add_agent_btn, &starter_btn] {
            add_class(b, "glc-btn-sm");
            b.set_can_focus(false);
            roster_btns.pack_start(b, false, false, 0);
        }
        left.pack_start(&team_hdr, false, false, 0);
        left.pack_start(&roster_sw, true, true, 0);
        left.pack_start(&roster_btns, false, false, 0);

        // Board on the right.
        let board_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        board_box.set_margin_start(8);
        board_box.set_margin_end(8);
        board_box.set_margin_top(6);
        board_box.set_margin_bottom(8);
        board_box.set_homogeneous(true);
        let mut columns = Vec::new();
        for status in TaskStatus::COLUMNS {
            let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
            add_class(&col, "glc-team-column");
            col.set_size_request(190, -1);
            let hdr = gtk::Label::new(None);
            hdr.set_xalign(0.0);
            add_class(&hdr, "glc-section-title");
            let cards = gtk::Box::new(gtk::Orientation::Vertical, 6);
            let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
            sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
            sw.add(&cards);
            col.pack_start(&hdr, false, false, 2);
            col.pack_start(&sw, true, true, 0);
            board_box.pack_start(&col, true, true, 0);
            columns.push((status, hdr, cards));
        }
        let board_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        board_sw.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        board_sw.add(&board_box);

        let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
        paned.pack1(&left, false, false);
        paned.pack2(&board_sw, true, false);
        paned.set_position(270);

        let root_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root_box.pack_start(&top, false, false, 0);
        root_box.pack_start(&status_lbl, false, false, 2);
        root_box.pack_start(&paned, true, true, 0);
        window.add(&root_box);

        {
            let app = Rc::clone(app);
            add_agent_btn.connect_clicked(move |_| edit_agent(&app, None));
        }
        {
            let app = Rc::clone(app);
            starter_btn.connect_clicked(move |_| add_starter_team(&app));
        }
        {
            let app = Rc::clone(app);
            add_task_btn.connect_clicked(move |_| edit_task(&app, None));
        }

        let w = Self {
            root,
            store,
            board: RefCell::new(board),
            window,
            goal_entry,
            plan_btn,
            run_btn,
            stop_btn,
            merge_btn,
            starter_btn,
            status_lbl,
            roster,
            columns,
            card_activity: RefCell::new(HashMap::new()),
            agent_activity: RefCell::new(HashMap::new()),
            active: Cell::new(false),
            runs: RefCell::new(HashMap::new()),
            reserved: RefCell::new(HashSet::new()),
            phases: RefCell::new(HashMap::new()),
            merging_team: Cell::new(false),
            logs: RefCell::new(HashMap::new()),
        };
        if requeued {
            w.save();
        }
        w
    }

    fn connect(self: &Rc<Self>, app: &Rc<App>) {
        // Hidden, not destroyed: the team keeps working.
        self.window.connect_delete_event(|w, _| {
            w.hide();
            glib::Propagation::Stop
        });
        {
            let app = Rc::clone(app);
            self.plan_btn.connect_clicked(move |_| {
                if let Some(w) = current() {
                    w.plan(&app);
                }
            });
        }
        {
            let app = Rc::clone(app);
            self.goal_entry.connect_activate(move |_| {
                if let Some(w) = current() {
                    w.plan(&app);
                }
            });
        }
        {
            let app = Rc::clone(app);
            self.run_btn.connect_clicked(move |_| {
                let Some(w) = current() else { return };
                if w.active.get() {
                    w.active.set(false);
                    w.refresh(&app);
                } else if w.may_run(&app) {
                    w.active.set(true);
                    w.schedule(&app);
                }
            });
        }
        {
            let app = Rc::clone(app);
            self.stop_btn.connect_clicked(move |_| {
                let Some(w) = current() else { return };
                // Jobs still being prepared see `active` off and do not start.
                w.active.set(false);
                for active in w.runs.borrow().values() {
                    active.run.stop();
                }
                w.refresh(&app);
            });
        }
        {
            let app = Rc::clone(app);
            self.merge_btn
                .connect_clicked(move |_| merge_team_branch(&app));
        }
    }

    /// Whether this is still the window of the open project: a job of a window the IDE left
    /// must not touch the next project's board.
    fn is_current(self: &Rc<Self>) -> bool {
        current().is_some_and(|c| Rc::ptr_eq(&c, self))
    }

    fn save(&self) {
        if let Some(store) = &self.store {
            if let Err(e) = store.save(&self.board.borrow()) {
                self.status_lbl
                    .set_text(&format!("{}: {e}", self.root.display()));
            }
        }
    }

    fn set_status(&self, text: &str) {
        self.status_lbl.set_text(text);
    }

    /// Restricted Mode and AI Offline Mode allow agents to run; the reason shows here too.
    fn may_run(&self, app: &App) -> bool {
        if app.state.borrow().trust_state != glcode_core::state::ProjectTrustState::Trusted {
            self.set_status(&app.t_args("trust-required", &[("what", "agent team")]));
            return false;
        }
        if app.state.borrow().ai_sessions.offline_mode {
            self.set_status(&app.t("ai-offline-blocked"));
            return false;
        }
        true
    }

    /// Agents that are running or held for a job being prepared.
    fn busy_agents(&self) -> HashSet<String> {
        let mut busy: HashSet<String> = self.runs.borrow().keys().cloned().collect();
        busy.extend(self.reserved.borrow().iter().cloned());
        busy
    }

    /// A task an agent runs on, or GLCode works on.
    fn task_busy(&self, key: &str) -> bool {
        self.phases.borrow().contains_key(key)
            || self
                .runs
                .borrow()
                .values()
                .any(|r| r.job.task() == Some(key))
    }

    // ---- View ---------------------------------------------------------------------------

    /// Redraws the roster, the board and the controls.
    fn refresh(&self, app: &Rc<App>) {
        let team = team(app);
        let t = |k: &str| now_label(app, k);
        self.run_btn.set_label(&t(if self.active.get() {
            "team-pause"
        } else {
            "team-start"
        }));
        self.stop_btn
            .set_sensitive(!self.runs.borrow().is_empty() || !self.reserved.borrow().is_empty());
        self.plan_btn.set_sensitive(
            team.iter().any(|a| a.role == Role::Lead)
                && !self.runs.borrow().values().any(|r| r.job == Job::Plan),
        );
        self.merge_btn.set_sensitive(!self.merging_team.get());
        self.starter_btn.set_sensitive(team.is_empty());

        // Roster.
        for child in self.roster.children() {
            self.roster.remove(&child);
        }
        let mut agent_labels = HashMap::new();
        let runs = self.runs.borrow();
        if team.is_empty() {
            let empty = gtk::Label::new(Some(&t("team-empty")));
            empty.set_line_wrap(true);
            empty.set_margin_top(16);
            empty.set_margin_start(10);
            empty.set_margin_end(10);
            add_class(&empty, "glc-empty");
            self.roster.add(&empty);
        }
        for agent in &team {
            let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
            row.set_margin_start(10);
            row.set_margin_end(10);
            row.set_margin_top(6);
            row.set_margin_bottom(6);
            let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let name = gtk::Label::new(Some(&agent.name));
            add_class(&name, "glc-bold");
            let role = gtk::Label::new(Some(&t(&format!("team-role-{}", agent.role.id()))));
            add_class(&role, "glc-pill");
            add_class(&role, role_class(agent.role));
            let edit = gtk::Button::with_label("…");
            add_class(&edit, "glc-btn-sm");
            edit.set_can_focus(false);
            edit.set_tooltip_text(Some(&t("team-edit-agent")));
            {
                let app = Rc::clone(app);
                let id = agent.id.clone();
                edit.connect_clicked(move |_| edit_agent(&app, Some(&id)));
            }
            head.pack_start(&name, false, false, 0);
            head.pack_start(&role, false, false, 0);
            head.pack_end(&edit, false, false, 0);
            let mut meta = agent.harness.display_name().to_string();
            if let Some(m) = &agent.model {
                meta.push_str(&format!(" · {m}"));
            }
            if let Some(e) = agent.effort {
                meta.push_str(&format!(" · {}", e.id()));
            }
            let meta_lbl = gtk::Label::new(Some(&meta));
            meta_lbl.set_xalign(0.0);
            meta_lbl.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&meta_lbl, "glc-dim");
            let activity = gtk::Label::new(None);
            activity.set_xalign(0.0);
            activity.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&activity, "glc-team-activity");
            match runs.get(&agent.id) {
                Some(r) => {
                    let what = r
                        .job
                        .task()
                        .map_or_else(|| t("team-job-plan"), str::to_string);
                    activity.set_text(&format!("● {what}: {}", r.activity));
                }
                None if self.reserved.borrow().contains(&agent.id) => {
                    activity.set_text(&format!("● {}", t("team-preparing")));
                }
                None => activity.set_text(&t("team-idle")),
            }
            row.pack_start(&head, false, false, 0);
            row.pack_start(&meta_lbl, false, false, 0);
            row.pack_start(&activity, false, false, 0);
            self.roster.add(&row);
            agent_labels.insert(agent.id.clone(), activity);
        }
        self.roster.show_all();
        *self.agent_activity.borrow_mut() = agent_labels;

        // Board.
        let board = self.board.borrow();
        let names: HashMap<&str, &str> = team
            .iter()
            .map(|a| (a.id.as_str(), a.name.as_str()))
            .collect();
        let mut card_labels = HashMap::new();
        for (status, hdr, cards) in &self.columns {
            for child in cards.children() {
                cards.remove(&child);
            }
            let tasks: Vec<&Task> = board.tasks.iter().filter(|t| t.status == *status).collect();
            hdr.set_text(&format!(
                "{} ({})",
                t(&format!("team-col-{}", status.id().replace('_', "-"))),
                tasks.len()
            ));
            for task in tasks {
                let activity = runs
                    .values()
                    .find(|r| r.job.task() == Some(task.key.as_str()))
                    .map(|r| r.activity.clone())
                    .or_else(|| {
                        self.phases
                            .borrow()
                            .get(&task.key)
                            .map(|p| t(p.label_key()))
                    });
                let waiting: Vec<&str> = task
                    .deps
                    .iter()
                    .filter(|d| board.task(d).is_some_and(|t| t.status != TaskStatus::Done))
                    .map(String::as_str)
                    .collect();
                let (card, label) = self.card(app, task, &names, activity, &waiting);
                cards.pack_start(&card, false, false, 0);
                card_labels.insert(task.key.clone(), label);
            }
            cards.show_all();
        }
        *self.card_activity.borrow_mut() = card_labels;
    }

    fn card(
        &self,
        app: &Rc<App>,
        task: &Task,
        names: &HashMap<&str, &str>,
        activity: Option<String>,
        waiting: &[&str],
    ) -> (gtk::EventBox, gtk::Label) {
        let t = |k: &str| now_label(app, k);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 3);
        add_class(&body, "glc-team-card");
        set_class(&body, "glc-team-card-running", activity.is_some());
        let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let key = gtk::Label::new(Some(&task.key));
        add_class(&key, "glc-dim");
        let role = gtk::Label::new(Some(&t(&format!("team-role-{}", task.role.id()))));
        add_class(&role, "glc-pill");
        add_class(&role, role_class(task.role));
        head.pack_start(&key, false, false, 0);
        head.pack_end(&role, false, false, 0);
        let title = gtk::Label::new(Some(&task.title));
        title.set_xalign(0.0);
        title.set_line_wrap(true);
        title.set_line_wrap_mode(pango::WrapMode::WordChar);
        add_class(&title, "glc-bold");
        body.pack_start(&head, false, false, 0);
        body.pack_start(&title, false, false, 0);
        if let Some(name) = task.assignee.as_deref().and_then(|id| names.get(id)) {
            let who = gtk::Label::new(Some(&format!("@ {name}")));
            who.set_xalign(0.0);
            add_class(&who, "glc-dim");
            body.pack_start(&who, false, false, 0);
        }
        if task.status == TaskStatus::Todo && !waiting.is_empty() {
            let waits = gtk::Label::new(Some(
                &app.t_args("team-waits-for", &[("deps", &waiting.join(", "))]),
            ));
            waits.set_xalign(0.0);
            waits.set_ellipsize(pango::EllipsizeMode::End);
            add_class(&waits, "glc-dim");
            body.pack_start(&waits, false, false, 0);
        }
        let activity_lbl = gtk::Label::new(activity.as_deref());
        activity_lbl.set_xalign(0.0);
        activity_lbl.set_ellipsize(pango::EllipsizeMode::End);
        add_class(&activity_lbl, "glc-team-activity");
        body.pack_start(&activity_lbl, false, false, 0);
        let ev = gtk::EventBox::new();
        ev.add(&body);
        {
            let app = Rc::clone(app);
            let key = task.key.clone();
            ev.connect_button_release_event(move |_, e| {
                if e.button() == 1 {
                    edit_task(&app, Some(&key));
                }
                glib::Propagation::Stop
            });
        }
        (ev, activity_lbl)
    }

    // ---- Running ------------------------------------------------------------------------

    fn spec(agent: &TeamAgent, prompt: String, cwd: &Path, access: Access) -> RunSpec {
        RunSpec {
            harness: agent.harness,
            prompt,
            cwd: cwd.to_path_buf(),
            model: agent.model.clone(),
            effort: agent.effort,
            access,
            resume: None,
            add_dirs: Vec::new(),
        }
    }

    /// Starts `spec` for `agent` doing `job`; false (with the reason shown) when the CLI is
    /// missing or does not start.
    fn launch(self: &Rc<Self>, app: &Rc<App>, agent: &TeamAgent, job: Job, spec: &RunSpec) -> bool {
        let Some(program) = agent_run::find_harness(agent.harness) else {
            let msg = app.t_args(
                "ai-not-installed-warn",
                &[("bin", agent.harness.binary_name())],
            );
            self.set_status(&msg);
            return false;
        };
        match agent_run::start(spec, &program) {
            Ok((run, rx)) => {
                self.runs.borrow_mut().insert(
                    agent.id.clone(),
                    ActiveRun {
                        run,
                        job: job.clone(),
                        activity: now_label(app, "ai-chat-working"),
                    },
                );
                pump(app, Rc::clone(self), agent.id.clone(), job, rx);
                true
            }
            Err(e) => {
                self.set_status(&format!("{}: {e}", program.display()));
                false
            }
        }
    }

    /// The lead splits the goal into tasks (read-only, in the project).
    fn plan(self: &Rc<Self>, app: &Rc<App>) {
        let goal = self.goal_entry.text().trim().to_string();
        let planning = self.runs.borrow().values().any(|r| r.job == Job::Plan);
        if goal.is_empty() || planning || !self.may_run(app) {
            return;
        }
        let team = team(app);
        let busy = self.busy_agents();
        let Some(lead) = team
            .iter()
            .find(|a| a.role == Role::Lead && !busy.contains(&a.id))
        else {
            self.set_status(&app.t("team-no-lead"));
            return;
        };
        self.board.borrow_mut().goal = goal.clone();
        self.save();
        let prompt = plan_prompt(lead, &goal, &team, &self.board.borrow());
        let spec = Self::spec(lead, prompt, &self.root, Access::ReadOnly);
        if self.launch(app, lead, Job::Plan, &spec) {
            self.set_status(&app.t_args("team-planning", &[("lead", &lead.name)]));
        }
        self.refresh(app);
    }

    /// Hands ready tasks to idle agents and finished work to idle reviewers.
    fn schedule(self: &Rc<Self>, app: &Rc<App>) {
        if !self.active.get() {
            self.refresh(app);
            return;
        }
        // AI Offline Mode switched on meanwhile: running agents finish, nothing new starts.
        if !self.may_run(app) {
            self.active.set(false);
            self.refresh(app);
            return;
        }
        let team = team(app);
        let assignments = next_assignments(&self.board.borrow(), &team, &self.busy_agents());
        for (key, agent_id) in assignments {
            if let Some(agent) = team.iter().find(|a| a.id == agent_id) {
                self.start_work(app, agent.clone(), key);
            }
        }
        let in_review: Vec<(String, String)> = self
            .board
            .borrow()
            .tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Review && !self.task_busy(&t.key))
            .map(|t| (t.key.clone(), t.assignee.clone().unwrap_or_default()))
            .collect();
        for (key, author) in in_review {
            if !can_review(&team, &author) {
                self.merge(app, key, None);
                continue;
            }
            if let Some(reviewer) = pick_reviewer(&team, &self.busy_agents(), &author) {
                self.start_review(app, reviewer.clone(), key);
            }
        }
        self.refresh(app);
    }

    /// Moves the task to In progress at once (so no other agent takes it), prepares its
    /// worktree off the UI thread and starts the agent there.
    fn start_work(self: &Rc<Self>, app: &Rc<App>, agent: TeamAgent, key: String) {
        {
            let mut board = self.board.borrow_mut();
            let Some(task) = board.task_mut(&key) else {
                return;
            };
            // A new assignee starts a new session; the same one continues its own.
            if task.assignee.as_deref() != Some(agent.id.as_str()) {
                task.cli_session = None;
            }
            task.status = TaskStatus::InProgress;
            task.assignee = Some(agent.id.clone());
            task.note(GLCODE, format!("Started by {}.", agent.name));
        }
        self.save();
        self.phases
            .borrow_mut()
            .insert(key.clone(), Phase::Worktree);
        self.reserved.borrow_mut().insert(agent.id.clone());
        let root = self.root.clone();
        let k = key.clone();
        let this = Rc::clone(self);
        super::bg::run(
            app,
            move || prepare_task_worktree(&root, &k),
            move |app, res| {
                let w = this;
                if !w.is_current() {
                    return;
                }
                w.phases.borrow_mut().remove(&key);
                w.reserved.borrow_mut().remove(&agent.id);
                let (dir, branch) = match res {
                    Ok(v) => v,
                    Err(e) => {
                        w.fail_task(&key, &e);
                        w.after_change(app);
                        return;
                    }
                };
                let spec = {
                    let mut board = w.board.borrow_mut();
                    let goal = board.goal.clone();
                    let Some(task) = board.task_mut(&key) else {
                        return;
                    };
                    task.branch = Some(branch);
                    task.worktree = Some(dir.clone());
                    if !w.active.get() {
                        task.status = TaskStatus::Todo;
                        task.note(GLCODE, "Stopped before the agent started.");
                        None
                    } else {
                        let mut spec = Self::spec(
                            &agent,
                            work_prompt(&agent, task, &goal),
                            &dir,
                            agent.access,
                        );
                        spec.resume = task.cli_session.clone();
                        Some(spec)
                    }
                };
                if let Some(spec) = spec {
                    if !w.launch(app, &agent, Job::Work(key.clone()), &spec) {
                        if let Some(t) = w.board.borrow_mut().task_mut(&key) {
                            t.status = TaskStatus::Todo;
                        }
                        w.active.set(false);
                    }
                }
                w.save();
                w.refresh(app);
            },
        );
    }

    fn start_review(self: &Rc<Self>, app: &Rc<App>, reviewer: TeamAgent, key: String) {
        let dir = self
            .board
            .borrow()
            .task(&key)
            .and_then(|t| t.worktree.clone());
        let Some(dir) = dir else {
            self.fail_task(&key, "the task has no worktree to review");
            self.save();
            return;
        };
        if let Some(t) = self.board.borrow_mut().task_mut(&key) {
            t.note(GLCODE, format!("Review by {}.", reviewer.name));
        }
        self.phases.borrow_mut().insert(key.clone(), Phase::Diff);
        self.reserved.borrow_mut().insert(reviewer.id.clone());
        let d = dir.clone();
        let this = Rc::clone(self);
        super::bg::run(
            app,
            move || task_diff(&d),
            move |app, diff| {
                let w = this;
                if !w.is_current() {
                    return;
                }
                w.phases.borrow_mut().remove(&key);
                w.reserved.borrow_mut().remove(&reviewer.id);
                let diff = match diff {
                    Ok(d) => d,
                    Err(e) => {
                        w.fail_task(&key, &e);
                        w.after_change(app);
                        return;
                    }
                };
                if !w.active.get() {
                    w.refresh(app);
                    return;
                }
                let spec = {
                    let board = w.board.borrow();
                    let Some(task) = board.task(&key) else { return };
                    Self::spec(
                        &reviewer,
                        review_prompt(&reviewer, task, &diff),
                        &dir,
                        Access::ReadOnly,
                    )
                };
                if !w.launch(app, &reviewer, Job::Review(key), &spec) {
                    w.active.set(false);
                }
                w.save();
                w.refresh(app);
            },
        );
    }

    /// Handles an event of `agent_id`'s run.
    fn on_event(&self, app: &App, agent_id: &str, job: &Job, event: &AgentEvent) {
        if let (Job::Work(key), AgentEvent::Session { id }) = (job, event) {
            if let Some(t) = self.board.borrow_mut().task_mut(key) {
                t.cli_session = Some(id.clone());
            }
        }
        let Some(text) = activity_of(app, event) else {
            return;
        };
        if let Some(r) = self.runs.borrow_mut().get_mut(agent_id) {
            r.activity = text.clone();
        }
        if let Some(l) = self.agent_activity.borrow().get(agent_id) {
            let what = job
                .task()
                .map_or_else(|| now_label(app, "team-job-plan"), str::to_string);
            l.set_text(&format!("● {what}: {text}"));
        }
        if let Some(key) = job.task() {
            if let Some(l) = self.card_activity.borrow().get(key) {
                l.set_text(&text);
            }
            let mut logs = self.logs.borrow_mut();
            let log = logs.entry(key.to_string()).or_default();
            log.push(text);
            if log.len() > MAX_LOG_LINES {
                log.remove(0);
            }
        }
    }

    /// A run ended: the plan lands on the board, work goes to review, reviews decide.
    fn on_finished(self: &Rc<Self>, app: &Rc<App>, agent_id: &str, job: Job, outcome: RunOutcome) {
        self.runs.borrow_mut().remove(agent_id);
        let name = team(app)
            .into_iter()
            .find(|a| a.id == agent_id)
            .map(|a| a.name)
            .unwrap_or_else(|| GLCODE.into());
        match job {
            Job::Plan => self.plan_finished(app, &name, outcome),
            Job::Work(key) => self.work_finished(app, &name, key, outcome),
            Job::Review(key) => self.review_finished(app, &name, key, outcome),
        }
        self.after_change(app);
    }

    fn after_change(self: &Rc<Self>, app: &Rc<App>) {
        self.save();
        self.schedule(app);
    }

    fn plan_finished(&self, app: &App, lead: &str, outcome: RunOutcome) {
        if outcome.stopped {
            self.set_status(&app.t("ai-chat-stopped"));
            return;
        }
        if let Some(e) = outcome.error {
            self.set_status(&format!("{lead}: {e}"));
            return;
        }
        match parse_plan(&outcome.text) {
            Ok(plan) => {
                let keys = self.board.borrow_mut().add_plan(&plan);
                self.set_status(&app.t_args(
                    "team-planned",
                    &[("lead", lead), ("count", &keys.len().to_string())],
                ));
            }
            Err(e) => self.set_status(&format!("{lead}: {e}")),
        }
    }

    fn work_finished(self: &Rc<Self>, app: &Rc<App>, dev: &str, key: String, outcome: RunOutcome) {
        if outcome.stopped {
            if let Some(t) = self.board.borrow_mut().task_mut(&key) {
                t.status = TaskStatus::Todo;
                t.note(GLCODE, format!("Stopped while {dev} worked on it."));
            }
            return;
        }
        if let Some(e) = outcome.error {
            self.fail_task(&key, &format!("{dev}: {e}"));
            return;
        }
        let found = self
            .board
            .borrow()
            .task(&key)
            .and_then(|t| Some((t.worktree.clone()?, t.title.clone())));
        let Some((dir, title)) = found else { return };
        if let Some(t) = self.board.borrow_mut().task_mut(&key) {
            t.note(dev, outcome.text.trim());
        }
        self.phases.borrow_mut().insert(key.clone(), Phase::Commit);
        let k = key.clone();
        let this = Rc::clone(self);
        super::bg::run(
            app,
            move || commit_task(&dir, &k, &title),
            move |app, res| {
                let w = this;
                if !w.is_current() {
                    return;
                }
                w.phases.borrow_mut().remove(&key);
                match res {
                    Ok(committed) => {
                        if let Some(t) = w.board.borrow_mut().task_mut(&key) {
                            t.status = TaskStatus::Review;
                            // This round's requests are answered; the next review sets its own.
                            t.review_comments.clear();
                            if !committed {
                                t.note(GLCODE, "No changes to commit.");
                            }
                        }
                    }
                    Err(e) => w.fail_task(&key, &e),
                }
                w.after_change(app);
            },
        );
    }

    fn review_finished(
        self: &Rc<Self>,
        app: &Rc<App>,
        reviewer: &str,
        key: String,
        outcome: RunOutcome,
    ) {
        if outcome.stopped {
            return;
        }
        if let Some(e) = outcome.error {
            // Reviewed again by the next scheduling round, up to the attempt limit.
            self.fail_task(&key, &format!("{reviewer}: {e}"));
            if let Some(t) = self.board.borrow_mut().task_mut(&key) {
                if t.status != TaskStatus::Failed {
                    t.status = TaskStatus::Review;
                }
            }
            return;
        }
        match parse_review(&outcome.text) {
            Verdict::Approve => {
                if let Some(t) = self.board.borrow_mut().task_mut(&key) {
                    t.note(reviewer, "Approved.");
                }
                self.merge(app, key, Some(reviewer.to_string()));
            }
            Verdict::Changes(comments) => {
                let mut board = self.board.borrow_mut();
                let Some(t) = board.task_mut(&key) else {
                    return;
                };
                t.review_rounds += 1;
                for c in &comments {
                    t.note(reviewer, c.clone());
                }
                t.review_comments = comments;
                if t.review_rounds >= MAX_REVIEW_ROUNDS {
                    t.status = TaskStatus::Failed;
                    t.note(
                        GLCODE,
                        "The review sent it back too often; check it yourself.",
                    );
                } else {
                    t.status = TaskStatus::Todo;
                }
            }
        }
    }

    /// Merges the approved task's branch into the team branch. The task stays in Review until
    /// the merge succeeded, so tasks that depend on it start from the merged branch; a failed
    /// merge sends it back to its developer, and counts as a failed attempt.
    fn merge(self: &Rc<Self>, app: &Rc<App>, key: String, reviewer: Option<String>) {
        if self.phases.borrow().contains_key(&key) {
            return;
        }
        let found = self
            .board
            .borrow()
            .task(&key)
            .map(|t| (t.worktree.clone(), t.title.clone()));
        let Some((dir, title)) = found else { return };
        self.phases.borrow_mut().insert(key.clone(), Phase::Merge);
        let root = self.root.clone();
        let k = key.clone();
        let this = Rc::clone(self);
        super::bg::run(
            app,
            move || merge_task(&root, &k, &title, dir.as_deref()),
            move |app, res| {
                let w = this;
                if !w.is_current() {
                    return;
                }
                w.phases.borrow_mut().remove(&key);
                match res {
                    Ok(()) => {
                        if let Some(t) = w.board.borrow_mut().task_mut(&key) {
                            t.status = TaskStatus::Done;
                            t.worktree = None;
                            let by = reviewer.as_deref().unwrap_or("no reviewer");
                            t.note(GLCODE, format!("Merged into {TEAM_BRANCH} ({by})."));
                        }
                    }
                    Err(e) => {
                        let ask = format!(
                            "Merging into {TEAM_BRANCH} failed ({e}). Merge {TEAM_BRANCH} into \
                             your branch, resolve the conflicts and finish the task."
                        );
                        w.fail_task(&key, &ask);
                        if let Some(t) = w.board.borrow_mut().task_mut(&key) {
                            t.review_comments = vec![ask];
                        }
                    }
                }
                w.after_change(app);
            },
        );
    }

    /// Counts a failed attempt: the task goes back to To do, or to Failed after the limit.
    fn fail_task(&self, key: &str, reason: &str) {
        {
            let mut board = self.board.borrow_mut();
            let Some(t) = board.task_mut(key) else { return };
            t.attempts += 1;
            t.note(GLCODE, format!("Failed: {reason}"));
            t.status = if t.attempts >= MAX_ATTEMPTS {
                TaskStatus::Failed
            } else {
                TaskStatus::Todo
            };
        }
        self.set_status(&format!("{key}: {reason}"));
    }
}

fn role_class(role: Role) -> &'static str {
    match role {
        Role::Lead => "glc-accent",
        Role::Developer => "glc-info",
        Role::Reviewer => "glc-warning",
        Role::Tester => "glc-success",
    }
}

fn activity_of(app: &App, event: &AgentEvent) -> Option<String> {
    let l10n = &app.state.borrow().l10n;
    Some(match event {
        AgentEvent::ToolStart { verb, target, .. } => {
            let verb = super::agent_chat::verb_id(*verb);
            format!("{} {target}", l10n.t(&format!("ai-tool-{verb}")))
        }
        AgentEvent::Thinking { .. } => l10n.t("ai-chat-thinking"),
        AgentEvent::TextDelta { .. } | AgentEvent::Text { .. } => l10n.t("ai-chat-writing"),
        _ => return None,
    })
}

/// Delivers a run's events on the main loop until it finishes.
fn pump(
    app: &Rc<App>,
    w: Rc<TeamWindow>,
    agent_id: String,
    job: Job,
    rx: mpsc::Receiver<AgentEvent>,
) {
    let app = Rc::clone(app);
    glib::timeout_add_local(Duration::from_millis(60), move || {
        // The window was closed for another project: its runs were terminated.
        if !w.is_current() {
            return glib::ControlFlow::Break;
        }
        for _ in 0..200 {
            match rx.try_recv() {
                Ok(AgentEvent::Finished(outcome)) => {
                    w.on_finished(&app, &agent_id, job.clone(), outcome);
                    return glib::ControlFlow::Break;
                }
                Ok(event) => w.on_event(&app, &agent_id, &job, &event),
                Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    w.on_finished(&app, &agent_id, job.clone(), RunOutcome::default());
                    return glib::ControlFlow::Break;
                }
            }
        }
        glib::ControlFlow::Continue
    });
}

// ---- Git (off the UI thread) ----------------------------------------------------------

fn task_branch(key: &str) -> String {
    format!("glcode/task/{key}")
}

fn git_err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn team_git_lock() -> std::sync::MutexGuard<'static, ()> {
    TEAM_GIT.lock().unwrap_or_else(|e| e.into_inner())
}

fn branch_exists(repo: &GitRepo, branch: &str) -> bool {
    repo.run_git(&[
        "rev-parse",
        "--verify",
        "--quiet",
        &format!("refs/heads/{branch}"),
    ])
    .is_ok()
}

fn team_worktree(root: &Path) -> PathBuf {
    root.join(".glcode").join("worktrees").join("team")
}

/// The team branch, created at the project's `HEAD`, or moved forward to it when all its
/// work is already in `HEAD` (the user merged it): new tasks start from current code.
fn ensure_team_branch(root: &Path, repo: &GitRepo) -> Result<(), String> {
    let head = repo
        .run_git(&["rev-parse", "HEAD"])
        .map_err(git_err)?
        .trim()
        .to_string();
    if !branch_exists(repo, TEAM_BRANCH) {
        return repo
            .run_git(&["branch", TEAM_BRANCH, &head])
            .map(drop)
            .map_err(git_err);
    }
    let team_head = repo
        .run_git(&["rev-parse", &format!("refs/heads/{TEAM_BRANCH}")])
        .map_err(git_err)?;
    if team_head.trim() == head {
        return Ok(());
    }
    let merged = repo
        .run_git(&["merge-base", "--is-ancestor", TEAM_BRANCH, &head])
        .is_ok();
    if merged {
        let team_dir = team_worktree(root);
        if team_dir.join(".git").exists() {
            let team = GitRepo::open(&team_dir).map_err(git_err)?;
            team.run_git(&["merge", "--ff-only", "-q", &head])
                .map_err(git_err)?;
        } else {
            repo.run_git(&["branch", "-f", TEAM_BRANCH, &head])
                .map_err(git_err)?;
        }
    }
    Ok(())
}

/// The task's worktree (`.glcode/worktrees/task-<key>` on `glcode/task/<key>`, branched from
/// the team branch), created if missing.
fn prepare_task_worktree(root: &Path, key: &str) -> Result<(PathBuf, String), String> {
    let _git = team_git_lock();
    let repo = GitRepo::open(root).map_err(git_err)?;
    let branch = task_branch(key);
    let dir = root
        .join(".glcode")
        .join("worktrees")
        .join(format!("task-{key}"));
    if dir.join(".git").exists() {
        return Ok((dir, branch));
    }
    // A worktree deleted by hand leaves its registration behind.
    let _ = repo.run_git(&["worktree", "prune"]);
    if !branch_exists(&repo, &branch) {
        ensure_team_branch(root, &repo)?;
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(git_err)?;
    }
    let path = dir.to_string_lossy().into_owned();
    if branch_exists(&repo, &branch) {
        repo.run_git(&["worktree", "add", &path, &branch])
    } else {
        repo.run_git(&["worktree", "add", "-b", &branch, &path, TEAM_BRANCH])
    }
    .map_err(git_err)?;
    Ok((dir, branch))
}

/// Commits everything the agent changed in its worktree; false when there was nothing.
fn commit_task(dir: &Path, key: &str, title: &str) -> Result<bool, String> {
    let repo = GitRepo::open(dir).map_err(git_err)?;
    repo.run_git(&["add", "-A"]).map_err(git_err)?;
    let staged = repo
        .run_git(&["diff", "--cached", "--name-only"])
        .map_err(git_err)?;
    if staged.trim().is_empty() {
        return Ok(false);
    }
    repo.run_git(&["commit", "-q", "-m", &format!("{key}: {title}")])
        .map_err(git_err)?;
    Ok(true)
}

/// The task branch's change since it left the team branch.
fn task_diff(dir: &Path) -> Result<String, String> {
    GitRepo::open(dir)
        .and_then(|r| r.run_git(&["diff", &format!("{TEAM_BRANCH}...HEAD")]))
        .map_err(git_err)
}

/// Merges `glcode/task/<key>` into the team branch in the team's worktree
/// (`.glcode/worktrees/team`), then removes the task's worktree. A conflict is aborted.
fn merge_task(root: &Path, key: &str, title: &str, task_dir: Option<&Path>) -> Result<(), String> {
    let _git = team_git_lock();
    let repo = GitRepo::open(root).map_err(git_err)?;
    let team_dir = team_worktree(root);
    if !team_dir.join(".git").exists() {
        let _ = repo.run_git(&["worktree", "prune"]);
        repo.run_git(&["worktree", "add", &team_dir.to_string_lossy(), TEAM_BRANCH])
            .map_err(git_err)?;
    }
    let team = GitRepo::open(&team_dir).map_err(git_err)?;
    let message = format!("Merge {key}: {title}");
    if let Err(e) = team.run_git(&["merge", "--no-ff", "-q", "-m", &message, &task_branch(key)]) {
        let _ = team.run_git(&["merge", "--abort"]);
        return Err(git_err(e));
    }
    if let Some(dir) = task_dir {
        let _ = repo.run_git(&["worktree", "remove", "--force", &dir.to_string_lossy()]);
    }
    Ok(())
}

/// Removes a deleted task's worktree; its branch stays.
fn remove_task_worktree(root: &Path, dir: &Path) {
    let _git = team_git_lock();
    if let Ok(repo) = GitRepo::open(root) {
        let _ = repo.run_git(&["worktree", "remove", "--force", &dir.to_string_lossy()]);
    }
}

/// Merges the team branch into the project's current branch, after asking.
fn merge_team_branch(app: &Rc<App>) {
    let Some(w) = current() else { return };
    if w.merging_team.get() || !w.may_run(app) {
        return;
    }
    let branch = app
        .state
        .borrow()
        .git_branch
        .clone()
        .unwrap_or_else(|| "HEAD".into());
    let mut detail = app.t_args(
        "team-merge-detail",
        &[("branch", TEAM_BRANCH), ("target", &branch)],
    );
    let busy = w
        .runs
        .borrow()
        .values()
        .filter(|r| r.job.task().is_some())
        .count()
        + w.phases.borrow().len();
    if busy > 0 {
        detail.push_str("\n\n");
        detail.push_str(&app.t_args("team-merge-busy", &[("count", &busy.to_string())]));
    }
    if !confirm(
        app,
        &w.window,
        &app.t("team-merge-title"),
        &detail,
        &app.t("team-merge"),
    ) {
        return;
    }
    w.merging_team.set(true);
    w.refresh(app);
    let root = w.root.clone();
    super::bg::run(
        app,
        move || {
            let _git = team_git_lock();
            GitRepo::open(&root)
                .and_then(|r| {
                    r.run_git(&[
                        "merge",
                        "--no-ff",
                        "-m",
                        "Merge the agent team's work",
                        TEAM_BRANCH,
                    ])
                })
                .map_err(git_err)
        },
        move |app, res| {
            w.merging_team.set(false);
            if w.is_current() {
                match res {
                    Ok(_) => w.set_status(&app.t_args("team-merged", &[("branch", TEAM_BRANCH)])),
                    Err(e) => w.set_status(&e),
                }
                w.refresh(app);
            }
            app.sync_external_changes_now();
        },
    );
}

// ---- Dialogs --------------------------------------------------------------------------

/// A yes/no question over the team window.
fn confirm(app: &App, parent: &gtk::Window, title: &str, detail: &str, accept: &str) -> bool {
    let d = gtk::MessageDialog::new(
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        gtk::MessageType::Question,
        gtk::ButtonsType::None,
        title,
    );
    d.set_secondary_text(Some(detail));
    d.add_button(&app.t("ui-cancel"), gtk::ResponseType::Cancel);
    d.add_button(accept, gtk::ResponseType::Accept);
    let ok = d.run() == gtk::ResponseType::Accept;
    // SAFETY: the dialog is not used afterwards.
    unsafe { d.destroy() };
    ok
}

fn combo(items: &[(&str, String)], active: &str) -> gtk::ComboBoxText {
    let c = gtk::ComboBoxText::new();
    for (id, label) in items {
        c.append(Some(id), label);
    }
    c.set_active_id(Some(active));
    c
}

fn text_view(text: &str, height: i32) -> (gtk::ScrolledWindow, gtk::TextView) {
    let view = gtk::TextView::new();
    view.set_wrap_mode(gtk::WrapMode::WordChar);
    view.set_left_margin(6);
    view.set_right_margin(6);
    if let Some(b) = view.buffer() {
        b.set_text(text);
    }
    let sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    sw.set_size_request(-1, height);
    sw.add(&view);
    add_class(&sw, "glc-db-sql-frame");
    (sw, view)
}

fn view_text(view: &gtk::TextView) -> String {
    view.buffer()
        .and_then(|b| {
            let (s, e) = b.bounds();
            b.text(&s, &e, false)
        })
        .map(|t| t.to_string())
        .unwrap_or_default()
}

fn form_row(grid: &gtk::Grid, row: i32, label: &str, widget: &impl IsA<gtk::Widget>) {
    let l = gtk::Label::new(Some(label));
    l.set_xalign(1.0);
    add_class(&l, "glc-dim");
    grid.attach(&l, 0, row, 1, 1);
    widget.set_hexpand(true);
    grid.attach(widget, 1, row, 1, 1);
}

fn dialog(app: &App, parent: &gtk::Window, title: &str) -> (gtk::Dialog, gtk::Grid) {
    let d = gtk::Dialog::with_buttons(
        Some(title),
        Some(parent),
        gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
        &[
            (&app.t("ui-cancel"), gtk::ResponseType::Cancel),
            (&app.t("team-save"), gtk::ResponseType::Accept),
        ],
    );
    d.set_default_size(560, -1);
    let grid = gtk::Grid::new();
    grid.set_row_spacing(6);
    grid.set_column_spacing(10);
    grid.set_margin_start(12);
    grid.set_margin_end(12);
    grid.set_margin_top(12);
    grid.set_margin_bottom(12);
    d.content_area().pack_start(&grid, true, true, 0);
    (d, grid)
}

/// Adds an agent (`id` None) or edits one, saving the team to the user's settings.
fn edit_agent(app: &Rc<App>, id: Option<&str>) {
    let Some(w) = current() else { return };
    let team = team(app);
    let existing = id.and_then(|id| team.iter().find(|a| a.id == id)).cloned();
    let agent = existing.clone().unwrap_or_else(|| TeamAgent {
        id: new_agent_id(&team),
        name: String::new(),
        role: Role::Developer,
        harness: first_installed(),
        model: None,
        effort: None,
        access: Access::Edits,
        instructions: String::new(),
    });
    let title = app.t(if existing.is_some() {
        "team-edit-agent"
    } else {
        "team-add-agent"
    });
    let (d, grid) = dialog(app, &w.window, &title);
    let name = gtk::Entry::new();
    name.set_text(&agent.name);
    let roles: Vec<(&str, String)> = Role::ALL
        .iter()
        .map(|r| (r.id(), app.t(&format!("team-role-{}", r.id()))))
        .collect();
    let role = combo(&roles, agent.role.id());
    let clis: Vec<(&str, String)> = HarnessKind::ALL
        .iter()
        .map(|h| (h.binary_name(), h.display_name().to_string()))
        .collect();
    let cli = combo(&clis, agent.harness.binary_name());
    let model = gtk::Entry::new();
    model.set_text(agent.model.as_deref().unwrap_or_default());
    model.set_placeholder_text(Some(&app.t("ai-chat-model-default")));
    let mut efforts: Vec<(&str, String)> = vec![("", app.t("ai-chat-effort-default"))];
    efforts.extend(Effort::ALL.iter().map(|e| (e.id(), e.id().to_string())));
    let effort = combo(&efforts, agent.effort.map_or("", Effort::id));
    let accesses: Vec<(&str, String)> = Access::ALL
        .iter()
        .map(|a| {
            (
                a.id(),
                app.t(&format!("ai-access-{}", a.id().replace('_', "-"))),
            )
        })
        .collect();
    let access = combo(&accesses, agent.access.id());
    let (instr_sw, instr) = text_view(&agent.instructions, 90);
    form_row(&grid, 0, &app.t("team-agent-name"), &name);
    form_row(&grid, 1, &app.t("team-agent-role"), &role);
    form_row(&grid, 2, &app.t("ai-harness-label"), &cli);
    form_row(&grid, 3, &app.t("team-agent-model"), &model);
    form_row(&grid, 4, &app.t("team-agent-effort"), &effort);
    form_row(&grid, 5, &app.t("team-agent-access"), &access);
    form_row(&grid, 6, &app.t("team-agent-instructions"), &instr_sw);
    if let Some(e) = &existing {
        let remove = gtk::Button::with_label(&app.t("team-remove-agent"));
        add_class(&remove, "destructive-action");
        let (app2, d2, removed_id) = (Rc::clone(app), d.clone(), e.id.clone());
        remove.connect_clicked(move |_| {
            save_team(&app2, |team| team.retain(|a| a.id != removed_id));
            d2.response(gtk::ResponseType::Cancel);
        });
        d.add_action_widget(&remove, gtk::ResponseType::None);
    }
    d.show_all();
    let accepted = d.run() == gtk::ResponseType::Accept;
    if accepted && w.is_current() {
        let name = name.text().trim().to_string();
        let edited = TeamAgent {
            name: if name.is_empty() {
                agent.id.clone()
            } else {
                name
            },
            role: role
                .active_id()
                .and_then(|r| Role::from_id(&r))
                .unwrap_or(Role::Developer),
            harness: cli
                .active_id()
                .and_then(|h| HarnessKind::from_binary_name(&h))
                .unwrap_or(HarnessKind::ClaudeCode),
            model: Some(model.text().trim().to_string()).filter(|m| !m.is_empty()),
            effort: effort.active_id().and_then(|e| Effort::from_id(&e)),
            access: access
                .active_id()
                .and_then(|a| Access::from_id(&a))
                .unwrap_or_default(),
            instructions: view_text(&instr).trim().to_string(),
            ..agent
        };
        // Applied to the team as it is now, not as it was when the dialog opened.
        save_team(app, move |team| {
            match team.iter_mut().find(|a| a.id == edited.id) {
                Some(a) => *a = edited.clone(),
                None => team.push(edited.clone()),
            }
        });
    }
    // SAFETY: the dialog is not used afterwards.
    unsafe { d.destroy() };
}

fn new_agent_id(team: &[TeamAgent]) -> String {
    (1..)
        .map(|n| format!("agent-{n}"))
        .find(|id| team.iter().all(|a| a.id != *id))
        .unwrap_or_default()
}

fn first_installed() -> HarnessKind {
    HarnessKind::ALL
        .into_iter()
        .find(|h| agent_run::find_harness(*h).is_some())
        .unwrap_or(HarnessKind::ClaudeCode)
}

fn save_team(app: &Rc<App>, edit: impl Fn(&mut Vec<TeamAgent>)) {
    let res = app
        .state
        .borrow_mut()
        .edit_user_settings(|s| edit(&mut s.ai.team));
    if let Some(w) = current() {
        if let Err(e) = res {
            w.set_status(&e.to_string());
        }
        w.refresh(app);
    }
}

/// A lead, two developers and a reviewer on the installed CLIs, spread over them. The lead
/// can edit too: it takes tasks when every developer is busy.
fn add_starter_team(app: &Rc<App>) {
    let installed: Vec<HarnessKind> = HarnessKind::ALL
        .into_iter()
        .filter(|h| agent_run::find_harness(*h).is_some())
        .collect();
    if installed.is_empty() {
        if let Some(w) = current() {
            w.set_status(&app.t("rev-fix-none"));
        }
        return;
    }
    let pick = |i: usize| installed[i % installed.len()];
    let members = [
        ("Lead", Role::Lead, pick(0), Access::Edits),
        ("Dev 1", Role::Developer, pick(1), Access::Edits),
        ("Dev 2", Role::Developer, pick(2), Access::Edits),
        ("Reviewer", Role::Reviewer, pick(3), Access::ReadOnly),
    ];
    save_team(app, |team| {
        if !team.is_empty() {
            return;
        }
        for (name, role, harness, access) in members {
            let id = new_agent_id(team);
            team.push(TeamAgent {
                id,
                name: name.into(),
                role,
                harness,
                model: None,
                effort: None,
                access,
                instructions: String::new(),
            });
        }
    });
}

/// Adds a task (`key` None) or shows and edits one: its details, history and the activity of
/// its runs. A busy task's column cannot change, and it cannot be deleted.
fn edit_task(app: &Rc<App>, key: Option<&str>) {
    let Some(w) = current() else { return };
    let task = key.and_then(|k| w.board.borrow().task(k).cloned());
    let title_text = match &task {
        Some(t) => format!("{} · {}", t.key, t.title),
        None => app.t("team-add-task"),
    };
    let (d, grid) = dialog(app, &w.window, &title_text);
    let title = gtk::Entry::new();
    let (desc_sw, desc) = text_view(task.as_ref().map_or("", |t| t.description.as_str()), 90);
    let acceptance_text = task
        .as_ref()
        .map(|t| t.acceptance.join("\n"))
        .unwrap_or_default();
    let (acc_sw, acc) = text_view(&acceptance_text, 60);
    let roles: Vec<(&str, String)> = [Role::Developer, Role::Tester]
        .iter()
        .map(|r| (r.id(), app.t(&format!("team-role-{}", r.id()))))
        .collect();
    let role = combo(
        &roles,
        task.as_ref().map_or(Role::Developer, |t| t.role).id(),
    );
    let statuses: Vec<(&str, String)> = TaskStatus::COLUMNS
        .iter()
        .map(|s| {
            (
                s.id(),
                app.t(&format!("team-col-{}", s.id().replace('_', "-"))),
            )
        })
        .collect();
    let status = combo(
        &statuses,
        task.as_ref().map_or(TaskStatus::Todo, |t| t.status).id(),
    );
    status.set_sensitive(!key.is_some_and(|k| w.task_busy(k)));
    if let Some(t) = &task {
        title.set_text(&t.title);
    }
    form_row(&grid, 0, &app.t("team-task-title"), &title);
    form_row(&grid, 1, &app.t("team-task-description"), &desc_sw);
    form_row(&grid, 2, &app.t("team-task-acceptance"), &acc_sw);
    form_row(&grid, 3, &app.t("team-agent-role"), &role);
    form_row(&grid, 4, &app.t("team-task-status"), &status);
    let deleted = Rc::new(Cell::new(false));
    if let Some(t) = &task {
        let mut history: Vec<String> = t
            .notes
            .iter()
            .map(|n| format!("{} — {}", n.author, n.text))
            .collect();
        if let Some(log) = w.logs.borrow().get(&t.key) {
            history.push(String::new());
            history.extend(log.iter().map(|l| format!("  {l}")));
        }
        let (hist_sw, hist) = text_view(&history.join("\n"), 160);
        hist.set_editable(false);
        form_row(&grid, 5, &app.t("team-task-history"), &hist_sw);
        if let Some(b) = &t.branch {
            let branch = gtk::Label::new(Some(b));
            branch.set_xalign(0.0);
            branch.set_selectable(true);
            add_class(&branch, "glc-mono");
            form_row(&grid, 6, &app.t("team-task-branch"), &branch);
        }
        let delete = gtk::Button::with_label(&app.t("ai-chat-delete"));
        add_class(&delete, "destructive-action");
        let (app2, d2, k, deleted2) = (
            Rc::clone(app),
            d.clone(),
            t.key.clone(),
            Rc::clone(&deleted),
        );
        delete.connect_clicked(move |_| {
            let Some(w) = current() else { return };
            // Checked now: the team may have picked the task up while the dialog was open.
            if w.task_busy(&k) {
                w.set_status(&app2.t("team-task-busy"));
                return;
            }
            let detail = app2.t_args("team-delete-detail", &[("key", &k)]);
            if !confirm(
                &app2,
                &w.window,
                &app2.t("team-delete-title"),
                &detail,
                &app2.t("ai-chat-delete"),
            ) {
                return;
            }
            // Again after the question: the team works on while it is open.
            if !w.is_current() || w.task_busy(&k) {
                w.set_status(&app2.t("team-task-busy"));
                return;
            }
            let removed = {
                let mut board = w.board.borrow_mut();
                let dir = board.task(&k).and_then(|t| t.worktree.clone());
                board.tasks.retain(|t| t.key != k);
                dir
            };
            if let Some(dir) = removed {
                let root = w.root.clone();
                super::bg::run(&app2, move || remove_task_worktree(&root, &dir), |_, ()| {});
            }
            deleted2.set(true);
            d2.response(gtk::ResponseType::Cancel);
        });
        d.add_action_widget(&delete, gtk::ResponseType::None);
    }
    d.show_all();
    let accepted = d.run() == gtk::ResponseType::Accept;
    // Read before the dialog goes: destroying it clears its widgets.
    let title_text = title.text().trim().to_string();
    let role_choice = role.active_id();
    let status_choice = status.active_id();
    let acceptance_text = view_text(&acc);
    let description = view_text(&desc).trim().to_string();
    // SAFETY: the dialog is not used afterwards.
    unsafe { d.destroy() };
    // The IDE may have left the project while the dialog was open.
    if !w.is_current() || !(accepted || deleted.get()) {
        return;
    }
    if accepted {
        let role = role_choice
            .and_then(|r| Role::from_id(&r))
            .unwrap_or(Role::Developer);
        let new_status = status_choice
            .and_then(|s| {
                TaskStatus::COLUMNS
                    .into_iter()
                    .find(|c| c.id() == s.as_str())
            })
            .unwrap_or(TaskStatus::Todo);
        let acceptance: Vec<String> = acceptance_text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        // Only a column the user picked moves the task; the team may have moved it meanwhile.
        let moved = task.as_ref().is_none_or(|orig| orig.status != new_status);
        // Busy is checked after the dialog: the task may have started meanwhile.
        let busy = task.as_ref().is_some_and(|t| w.task_busy(&t.key));
        if !title_text.is_empty() {
            let mut board = w.board.borrow_mut();
            let key = match &task {
                Some(t) => Some(t.key.clone()).filter(|k| board.task(k).is_some()),
                None => Some(board.add_task(title_text.clone(), "", role, new_status)),
            };
            if let Some(t) = key.and_then(|k| board.task_mut(&k)) {
                t.title = title_text;
                t.description = description;
                t.acceptance = acceptance;
                t.role = role;
                if !busy && moved && t.status != new_status {
                    if t.status == TaskStatus::Failed {
                        // Moved back by hand: a fresh start.
                        t.attempts = 0;
                        t.review_rounds = 0;
                    }
                    t.status = new_status;
                }
            }
        }
    }
    w.after_change(app);
}
