//! Chat page of the AI Agents tool window: conversations with Claude Code, Codex CLI,
//! Antigravity CLI and OpenCode, run headless (`glcode_core::agent_run`) and shown as
//! messages, reasoning and tool calls instead of a terminal. Each project keeps its
//! conversations (`glcode_core::agent_chat::ChatStore`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use glcode_core::agent_chat::{ChatEntry, ChatSession, ChatStore};
use glcode_core::agent_run::{self, Access, AgentEvent, AgentRun, Effort, RunOutcome, ToolVerb};
use glcode_core::agents::HarnessKind;
use gtk::prelude::*;

use super::agents_panel::{create_agent_worktree, disable_combo_scroll, WorktreeSetupError};
use super::style::{add_class, set_class};
use super::App;

type SessionRef = Rc<RefCell<ChatSession>>;

/// Where [`AgentChat::send_prompt`] sends a message.
#[derive(Clone)]
pub(crate) enum ChatTarget {
    /// A new chat with this CLI and the page's other settings.
    New(HarnessKind),
    /// The chat with this id.
    Existing(String),
}

/// Most characters of a tool's input or output shown in its row; the transcript keeps more.
const TOOL_TEXT_CHARS: usize = 4000;
/// Most events handled per main-loop tick, so a burst of output cannot freeze the window.
const EVENTS_PER_TICK: usize = 200;

struct ToolRow {
    status: gtk::Label,
    output: gtk::Label,
}

/// Widgets of the shown conversation that later events of a running turn update.
#[derive(Default)]
struct LiveView {
    /// Text being streamed; the complete message replaces it.
    streaming: Option<gtk::Label>,
    /// Reasoning block that the next piece of reasoning extends.
    thinking: Option<gtk::Label>,
    tools: HashMap<String, ToolRow>,
}

/// A turn whose CLI is running.
struct RunningTurn {
    run: AgentRun,
    /// The conversation the turn records into, and where it is saved: kept by the turn, so a
    /// project switch or a reload of the list does not lose it.
    session: SessionRef,
    store: Option<ChatStore>,
    /// What the agent is doing now, for the activity line.
    activity: String,
}

pub(crate) struct AgentChat {
    pub root: gtk::Box,
    chats_combo: gtk::ComboBoxText,
    new_btn: gtk::Button,
    delete_btn: gtk::Button,
    remove_wt_btn: gtk::Button,
    harness_combo: gtk::ComboBoxText,
    model_combo: gtk::ComboBoxText,
    effort_combo: gtk::ComboBoxText,
    access_combo: gtk::ComboBoxText,
    worktree_check: gtk::CheckButton,
    meta_lbl: gtk::Label,
    scroll: gtk::ScrolledWindow,
    transcript: gtk::Box,
    empty_lbl: gtk::Label,
    activity_spinner: gtk::Spinner,
    activity_lbl: gtk::Label,
    input: gtk::TextView,
    send_btn: gtk::Button,
    stop_btn: gtk::Button,

    /// Project whose conversations are loaded.
    loaded_root: RefCell<Option<PathBuf>>,
    store: RefCell<Option<ChatStore>>,
    sessions: RefCell<Vec<SessionRef>>,
    /// The shown conversation; `None` is a new one, created by its first message.
    selected: RefCell<Option<String>>,
    /// Running turns by conversation id.
    running: RefCell<HashMap<String, RunningTurn>>,
    /// Conversations deleted while a turn ran: its end must not save them again.
    deleted: RefCell<HashSet<String>>,
    /// A worktree is being created or removed: no message may be sent meanwhile.
    worktree_busy: Cell<bool>,
    live: RefCell<LiveView>,
    /// Set while the widgets are filled from code, so their signals change nothing.
    syncing: Cell<bool>,
    models: RefCell<HashMap<HarnessKind, Vec<String>>>,
    models_loading: RefCell<HashSet<HarnessKind>>,
}

fn label(text: &str, class: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_halign(gtk::Align::Start);
    l.set_xalign(0.0);
    l.set_line_wrap(true);
    l.set_line_wrap_mode(pango::WrapMode::WordChar);
    l.set_selectable(true);
    add_class(&l, class);
    l
}

fn cut_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}\n…", &s[..i]),
        None => s.to_string(),
    }
}

/// Session ids: creation time in milliseconds, the process id and a counter.
fn new_session_id() -> String {
    thread_local!(static SEQ: Cell<u32> = const { Cell::new(0) });
    let seq = SEQ.with(|s| {
        s.set(s.get() + 1);
        s.get()
    });
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("{millis}-{}-{seq}", std::process::id())
}

fn chat(app: &App) -> &AgentChat {
    &app.panels.agents_panel.chat
}

fn tokens(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

impl AgentChat {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        add_class(&root, "glc-agent-chat");

        // Conversations: picker, new, delete, remove worktree.
        let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_class(&top, "glc-subbar");
        let chats_combo = gtk::ComboBoxText::new();
        disable_combo_scroll(&chats_combo);
        // Long titles are cut, so the page still fits a narrow right panel.
        for cell in chats_combo.cells() {
            cell.set_property("ellipsize", pango::EllipsizeMode::End);
        }
        let new_btn = gtk::Button::with_label("New Chat");
        let delete_btn = gtk::Button::with_label("Delete");
        let remove_wt_btn = gtk::Button::with_label("Remove Worktree");
        for b in [&new_btn, &delete_btn, &remove_wt_btn] {
            add_class(b, "glc-btn-sm");
            b.set_can_focus(false);
        }
        top.pack_start(&chats_combo, true, true, 0);
        top.pack_end(&remove_wt_btn, false, false, 0);
        top.pack_end(&delete_btn, false, false, 0);
        top.pack_end(&new_btn, false, false, 0);

        // Settings of the conversation. A flow box wraps them in a narrow right panel.
        let settings = gtk::FlowBox::new();
        settings.set_selection_mode(gtk::SelectionMode::None);
        settings.set_column_spacing(6);
        settings.set_row_spacing(4);
        settings.set_margin_start(8);
        settings.set_margin_end(8);
        settings.set_margin_top(4);
        settings.set_max_children_per_line(5);
        let harness_combo = gtk::ComboBoxText::new();
        for kind in HarnessKind::ALL {
            harness_combo.append(Some(kind.binary_name()), kind.display_name());
        }
        harness_combo.set_active_id(Some(HarnessKind::ClaudeCode.binary_name()));
        let model_combo = gtk::ComboBoxText::with_entry();
        if let Some(entry) = model_combo
            .child()
            .and_then(|c| c.downcast::<gtk::Entry>().ok())
        {
            entry.set_width_chars(14);
        }
        let effort_combo = gtk::ComboBoxText::new();
        let access_combo = gtk::ComboBoxText::new();
        for c in [&harness_combo, &model_combo, &effort_combo, &access_combo] {
            disable_combo_scroll(c);
        }
        let worktree_check = gtk::CheckButton::with_label("Worktree");
        worktree_check.set_can_focus(false);
        settings.add(&harness_combo);
        settings.add(&model_combo);
        settings.add(&effort_combo);
        settings.add(&access_combo);
        settings.add(&worktree_check);

        let meta_lbl = label("", "glc-dim");
        meta_lbl.set_selectable(false);
        meta_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
        meta_lbl.set_line_wrap(false);
        meta_lbl.set_margin_start(10);
        meta_lbl.set_margin_end(10);

        let transcript = gtk::Box::new(gtk::Orientation::Vertical, 8);
        transcript.set_margin_start(10);
        transcript.set_margin_end(10);
        transcript.set_margin_top(8);
        transcript.set_margin_bottom(8);
        let empty_lbl = label("", "glc-empty");
        empty_lbl.set_justify(gtk::Justification::Center);
        empty_lbl.set_halign(gtk::Align::Center);
        empty_lbl.set_selectable(false);
        empty_lbl.set_margin_top(24);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
        page.pack_start(&empty_lbl, false, false, 0);
        page.pack_start(&transcript, false, false, 0);
        let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.add(&page);
        add_class(&scroll, "glc-chat-scroll");

        let activity = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        activity.set_margin_start(10);
        activity.set_margin_end(10);
        let activity_spinner = gtk::Spinner::new();
        let activity_lbl = label("", "glc-dim");
        activity_lbl.set_selectable(false);
        activity_lbl.set_line_wrap(false);
        activity_lbl.set_ellipsize(pango::EllipsizeMode::End);
        activity.pack_start(&activity_spinner, false, false, 0);
        activity.pack_start(&activity_lbl, true, true, 0);

        let input = gtk::TextView::new();
        input.set_wrap_mode(gtk::WrapMode::WordChar);
        input.set_left_margin(6);
        input.set_right_margin(6);
        input.set_top_margin(4);
        input.set_bottom_margin(4);
        input.set_accepts_tab(false);
        let input_sw = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
        input_sw.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        input_sw.set_size_request(-1, 64);
        input_sw.add(&input);
        add_class(&input_sw, "glc-db-sql-frame");
        let send_btn = gtk::Button::with_label("Send");
        add_class(&send_btn, "glc-primary");
        let stop_btn = gtk::Button::with_label("Stop");
        add_class(&stop_btn, "glc-btn-sm");
        for b in [&send_btn, &stop_btn] {
            b.set_can_focus(false);
            b.set_valign(gtk::Align::End);
        }
        let buttons = gtk::Box::new(gtk::Orientation::Vertical, 4);
        buttons.pack_end(&send_btn, false, false, 0);
        buttons.pack_end(&stop_btn, false, false, 0);
        let input_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        input_row.set_margin_start(8);
        input_row.set_margin_end(8);
        input_row.set_margin_top(4);
        input_row.set_margin_bottom(8);
        input_row.pack_start(&input_sw, true, true, 0);
        input_row.pack_start(&buttons, false, false, 0);

        root.pack_start(&top, false, false, 0);
        root.pack_start(&settings, false, false, 0);
        root.pack_start(&meta_lbl, false, false, 2);
        root.pack_start(&scroll, true, true, 0);
        root.pack_start(&activity, false, false, 2);
        root.pack_start(&input_row, false, false, 0);

        Self {
            root,
            chats_combo,
            new_btn,
            delete_btn,
            remove_wt_btn,
            harness_combo,
            model_combo,
            effort_combo,
            access_combo,
            worktree_check,
            meta_lbl,
            scroll,
            transcript,
            empty_lbl,
            activity_spinner,
            activity_lbl,
            input,
            send_btn,
            stop_btn,
            loaded_root: RefCell::new(None),
            store: RefCell::new(None),
            sessions: RefCell::new(Vec::new()),
            selected: RefCell::new(None),
            running: RefCell::new(HashMap::new()),
            deleted: RefCell::new(HashSet::new()),
            worktree_busy: Cell::new(false),
            live: RefCell::new(LiveView::default()),
            syncing: Cell::new(false),
            models: RefCell::new(HashMap::new()),
            models_loading: RefCell::new(HashSet::new()),
        }
    }

    pub fn apply_labels(&self, app: &App) {
        let t = |k: &str| app.state.borrow().l10n.t(k);
        self.new_btn.set_label(&t("ai-chat-new"));
        self.delete_btn.set_label(&t("ai-chat-delete"));
        self.remove_wt_btn.set_label(&t("ai-remove-worktree"));
        self.worktree_check.set_label(&t("ai-chat-worktree"));
        self.worktree_check
            .set_tooltip_text(Some(&t("ai-isolate-worktree")));
        self.send_btn.set_label(&t("ai-chat-send"));
        self.stop_btn.set_label(&t("ai-chat-stop"));
        self.empty_lbl.set_text(&t("ai-chat-empty"));
        if let Some(entry) = self.model_entry() {
            entry.set_placeholder_text(Some(&t("ai-chat-model-default")));
        }
        self.syncing.set(true);
        let effort = self.effort_combo.active_id();
        self.effort_combo.remove_all();
        self.effort_combo
            .append(Some(""), &t("ai-chat-effort-default"));
        for e in Effort::ALL {
            self.effort_combo.append(Some(e.id()), e.id());
        }
        self.effort_combo
            .set_active_id(Some(effort.as_deref().unwrap_or("")));
        let access = self.access_combo.active_id();
        self.access_combo.remove_all();
        for a in Access::ALL {
            self.access_combo.append(
                Some(a.id()),
                &t(&format!("ai-access-{}", a.id().replace('_', "-"))),
            );
        }
        self.access_combo
            .set_active_id(Some(access.as_deref().unwrap_or(Access::default().id())));
        self.syncing.set(false);
        self.fill_chats_combo(app);
    }

    fn model_entry(&self) -> Option<gtk::Entry> {
        self.model_combo
            .child()
            .and_then(|c| c.downcast::<gtk::Entry>().ok())
    }

    fn selected_session(&self) -> Option<SessionRef> {
        let id = self.selected.borrow().clone()?;
        self.sessions
            .borrow()
            .iter()
            .find(|s| s.borrow().id == id)
            .cloned()
    }

    fn harness(&self) -> HarnessKind {
        self.harness_combo
            .active_id()
            .and_then(|id| HarnessKind::from_binary_name(&id))
            .unwrap_or(HarnessKind::ClaudeCode)
    }

    fn model(&self) -> Option<String> {
        self.model_combo
            .active_text()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
    }

    fn effort(&self) -> Option<Effort> {
        self.effort_combo
            .active_id()
            .and_then(|id| Effort::from_id(&id))
    }

    fn access(&self) -> Access {
        self.access_combo
            .active_id()
            .and_then(|id| Access::from_id(&id))
            .unwrap_or_default()
    }

    /// Loads the project's conversations the first time the page is shown, and again after
    /// the project changes (stopping the previous project's running turns).
    pub fn ensure_loaded(&self, app: &Rc<App>) {
        let root = app.state.borrow().workspace_root.clone();
        if self.loaded_root.borrow().as_deref() == Some(root.as_path()) {
            return;
        }
        // Turns of the previous project end as stopped; each saves itself to its own store.
        for turn in self.running.borrow().values() {
            turn.run.stop();
        }
        *self.loaded_root.borrow_mut() = Some(root.clone());
        self.sessions.borrow_mut().clear();
        *self.selected.borrow_mut() = None;
        let Some(data_dir) = glcode_common::paths::data_dir() else {
            *self.store.borrow_mut() = None;
            self.show_session(app);
            return;
        };
        let store = ChatStore::for_project(&data_dir, &root);
        *self.store.borrow_mut() = Some(store.clone());
        self.show_session(app);
        super::bg::run(
            app,
            move || store.load_all(),
            move |app, sessions| {
                let chat = &app.panels.agents_panel.chat;
                if chat.loaded_root.borrow().as_deref() != Some(root.as_path()) {
                    return;
                }
                // A chat started while the list loaded is already there.
                let known: HashSet<String> = chat
                    .sessions
                    .borrow()
                    .iter()
                    .map(|s| s.borrow().id.clone())
                    .collect();
                chat.sessions.borrow_mut().extend(
                    sessions
                        .into_iter()
                        .filter(|s| !known.contains(&s.id))
                        .map(|s| Rc::new(RefCell::new(s))),
                );
                if chat.selected.borrow().is_some() || !chat.input_text().is_empty() {
                    chat.fill_chats_combo(app);
                    return;
                }
                *chat.selected.borrow_mut() = chat
                    .sessions
                    .borrow()
                    .first()
                    .map(|s| s.borrow().id.clone());
                chat.show_session(app);
            },
        );
    }

    /// The loaded chats that can take a message now (not running), newest first, as
    /// `(id, label)`.
    pub fn idle_chats(&self) -> Vec<(String, String)> {
        let running = self.running.borrow();
        self.sessions
            .borrow()
            .iter()
            .map(|s| s.borrow())
            .filter(|s| !running.contains_key(&s.id))
            .map(|s| {
                let title = if s.title.is_empty() { &s.id } else { &s.title };
                (
                    s.id.clone(),
                    format!("{title} · {}", s.harness.display_name()),
                )
            })
            .collect()
    }

    /// Sends `prompt` to `target` as if typed: a new chat needs at least the Edits access,
    /// since the message asks for changes.
    pub fn send_prompt(&self, app: &Rc<App>, target: ChatTarget, prompt: &str) {
        match target {
            ChatTarget::New(harness) => {
                *self.selected.borrow_mut() = None;
                self.show_session(app);
                self.harness_combo
                    .set_active_id(Some(harness.binary_name()));
                if self.access() == Access::ReadOnly {
                    self.access_combo.set_active_id(Some(Access::Edits.id()));
                }
            }
            ChatTarget::Existing(id) => {
                if !self.sessions.borrow().iter().any(|s| s.borrow().id == id) {
                    return;
                }
                *self.selected.borrow_mut() = Some(id);
                self.show_session(app);
            }
        }
        if let Some(buf) = self.input.buffer() {
            buf.set_text(prompt);
        }
        self.send(app);
    }

    /// The window switched to another project: its conversations replace the previous ones
    /// if the page was used.
    pub fn project_changed(&self, app: &Rc<App>) {
        if self.loaded_root.borrow().is_some() {
            self.ensure_loaded(app);
        }
    }

    fn fill_chats_combo(&self, app: &App) {
        self.syncing.set(true);
        self.chats_combo.remove_all();
        self.chats_combo
            .append(Some(""), &app.state.borrow().l10n.t("ai-chat-new-entry"));
        for s in self.sessions.borrow().iter() {
            let s = s.borrow();
            let running = self.running.borrow().contains_key(&s.id);
            let title = if s.title.is_empty() {
                s.id.as_str()
            } else {
                s.title.as_str()
            };
            let marker = if running { "● " } else { "" };
            self.chats_combo.append(
                Some(&s.id),
                &format!("{marker}{title} · {}", s.harness.display_name()),
            );
        }
        let sel = self.selected.borrow().clone().unwrap_or_default();
        self.chats_combo.set_active_id(Some(&sel));
        self.syncing.set(false);
    }

    /// Shows the selected conversation (or a new one): settings, transcript and buttons.
    fn show_session(&self, app: &Rc<App>) {
        self.fill_chats_combo(app);
        self.syncing.set(true);
        let session = self.selected_session();
        if let Some(s) = &session {
            let s = s.borrow();
            self.harness_combo
                .set_active_id(Some(s.harness.binary_name()));
            self.fill_models(s.harness);
            if let Some(entry) = self.model_entry() {
                entry.set_text(s.model.as_deref().unwrap_or_default());
            }
            self.effort_combo
                .set_active_id(Some(s.effort.map_or("", Effort::id)));
            self.access_combo.set_active_id(Some(s.access.id()));
            self.worktree_check.set_active(s.branch.is_some());
        } else {
            self.fill_models(self.harness());
        }
        self.syncing.set(false);
        self.rebuild_transcript(app);
        self.sync_controls(app);
        self.load_models_async(app, self.harness());
    }

    fn sync_controls(&self, app: &App) {
        let session = self.selected_session();
        let is_new = session.is_none();
        let running = session
            .as_ref()
            .is_some_and(|s| self.running.borrow().contains_key(&s.borrow().id));
        // A conversation stays with its CLI and directory; model, effort and access may change
        // from one turn to the next.
        self.harness_combo.set_sensitive(is_new);
        self.worktree_check.set_sensitive(is_new);
        self.remove_wt_btn.set_visible(
            session
                .as_ref()
                .is_some_and(|s| s.borrow().branch.is_some()),
        );
        let busy = self.worktree_busy.get();
        self.remove_wt_btn.set_sensitive(!running && !busy);
        self.delete_btn.set_sensitive(!is_new && !busy);
        self.send_btn.set_sensitive(!running && !busy);
        self.input.set_sensitive(!busy);
        self.stop_btn.set_visible(running);
        self.activity_spinner.set_visible(running || busy);
        self.activity_lbl.set_visible(running || busy);
        if running || busy {
            self.activity_spinner.start();
        } else {
            self.activity_spinner.stop();
        }
        let activity = session
            .as_ref()
            .and_then(|s| {
                let id = s.borrow().id.clone();
                self.running.borrow().get(&id).map(|t| t.activity.clone())
            })
            .unwrap_or_else(|| app.state.borrow().l10n.t("ai-chat-working"));
        self.activity_lbl.set_text(&activity);
        let meta = match &session {
            Some(s) => {
                let s = s.borrow();
                let mut parts = vec![s.cwd.display().to_string()];
                if let Some(b) = &s.branch {
                    parts.push(
                        app.state
                            .borrow()
                            .l10n
                            .t_args("ai-chat-branch", &[("branch", b)]),
                    );
                }
                parts.join(" · ")
            }
            None => app.state.borrow().workspace_root.display().to_string(),
        };
        self.meta_lbl.set_text(&meta);
    }

    fn fill_models(&self, harness: HarnessKind) {
        let text = self.model_entry().map(|e| e.text());
        self.model_combo.remove_all();
        for m in self.models.borrow().get(&harness).into_iter().flatten() {
            self.model_combo.append(Some(m), m);
        }
        if let (Some(entry), Some(text)) = (self.model_entry(), text) {
            entry.set_text(&text);
        }
    }

    /// Asks the CLI for its models (it may take a few seconds), once per harness until it
    /// answers; not in AI Offline Mode, since some CLIs fetch the list.
    fn load_models_async(&self, app: &Rc<App>, harness: HarnessKind) {
        if self.models.borrow().contains_key(&harness)
            || app.state.borrow().ai_sessions.offline_mode
            || !self.models_loading.borrow_mut().insert(harness)
        {
            return;
        }
        super::bg::run(
            app,
            move || {
                let program = agent_run::find_harness(harness);
                agent_run::list_models(harness, program.as_deref())
            },
            move |app, models| {
                let chat = &app.panels.agents_panel.chat;
                chat.models_loading.borrow_mut().remove(&harness);
                if models.is_empty() {
                    return;
                }
                chat.models.borrow_mut().insert(harness, models);
                if chat.harness() == harness {
                    chat.syncing.set(true);
                    chat.fill_models(harness);
                    chat.syncing.set(false);
                }
            },
        );
    }

    /// Forgets the CLIs' model lists and asks the shown CLI again (the tool window's refresh).
    pub fn refresh_models(&self, app: &Rc<App>) {
        self.models.borrow_mut().clear();
        self.load_models_async(app, self.harness());
    }

    /// Writes a change of model, effort or access into the shown conversation.
    fn settings_changed(&self) {
        if self.syncing.get() {
            return;
        }
        if let Some(s) = self.selected_session() {
            let mut s = s.borrow_mut();
            s.model = self.model();
            s.effort = self.effort();
            s.access = self.access();
        }
    }

    // ---- Transcript ------------------------------------------------------------------

    fn rebuild_transcript(&self, app: &Rc<App>) {
        for child in self.transcript.children() {
            self.transcript.remove(&child);
        }
        *self.live.borrow_mut() = LiveView::default();
        let session = self.selected_session();
        let entries = session
            .as_ref()
            .map(|s| s.borrow().entries.clone())
            .unwrap_or_default();
        self.empty_lbl.set_visible(entries.is_empty());
        let cwd = session.map(|s| s.borrow().cwd.clone()).unwrap_or_default();
        for entry in &entries {
            match entry {
                ChatEntry::User { text } => self.add_user(text),
                ChatEntry::Agent { event } => self.add_event(app, event, &cwd),
            }
        }
        self.transcript.show_all();
        self.empty_lbl.set_visible(entries.is_empty());
        self.scroll_to_end();
    }

    fn append(&self, w: &impl IsA<gtk::Widget>) {
        self.transcript.pack_start(w, false, false, 0);
        w.show_all();
    }

    fn add_user(&self, text: &str) {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        add_class(&card, "glc-chat-user");
        card.pack_start(&label(text, "glc-chat-text"), false, false, 0);
        self.append(&card);
        let mut live = self.live.borrow_mut();
        live.thinking = None;
        live.streaming = None;
    }

    /// Adds an event of the shown conversation to the transcript.
    fn add_event(&self, app: &Rc<App>, event: &AgentEvent, cwd: &Path) {
        let mut live = self.live.borrow_mut();
        if !matches!(event, AgentEvent::Thinking { .. } | AgentEvent::Usage(_)) {
            live.thinking = None;
        }
        match event {
            AgentEvent::Session { .. } | AgentEvent::Usage(_) => {}
            AgentEvent::TextDelta { text } => {
                if let Some(l) = &live.streaming {
                    l.set_text(&format!("{}{text}", l.text()));
                } else {
                    let l = label(text, "glc-chat-text");
                    self.append(&l);
                    live.streaming = Some(l);
                }
            }
            AgentEvent::Text { text } => {
                if let Some(l) = live.streaming.take() {
                    self.transcript.remove(&l);
                }
                let body = super::markdown_view::markdown_widget(app, text, cwd);
                add_class(&body, "glc-chat-agent");
                self.append(&body);
            }
            AgentEvent::Thinking { text } => {
                if let Some(l) = &live.thinking {
                    l.set_text(&format!("{}{text}", l.text()));
                } else {
                    let exp = gtk::Expander::new(Some(&app.t("ai-chat-thinking")));
                    add_class(&exp, "glc-chat-thinking");
                    let l = label(text, "glc-dim");
                    exp.add(&l);
                    self.append(&exp);
                    live.thinking = Some(l);
                }
            }
            AgentEvent::ToolStart {
                id,
                verb,
                target,
                input,
                name,
            } => {
                let head = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let status = gtk::Label::new(Some("…"));
                add_class(&status, "glc-chat-tool-status");
                let verb_lbl =
                    gtk::Label::new(Some(&app.t(&format!("ai-tool-{}", verb_id(*verb)))));
                add_class(&verb_lbl, "glc-bold");
                let target_lbl =
                    gtk::Label::new(Some(if target.is_empty() { name } else { target }));
                target_lbl.set_ellipsize(pango::EllipsizeMode::Middle);
                target_lbl.set_xalign(0.0);
                add_class(&target_lbl, "glc-mono");
                head.pack_start(&status, false, false, 0);
                head.pack_start(&verb_lbl, false, false, 0);
                head.pack_start(&target_lbl, true, true, 0);
                let exp = gtk::Expander::new(None);
                exp.set_label_widget(Some(&head));
                exp.set_label_fill(true);
                add_class(&exp, "glc-chat-tool");
                let details = gtk::Box::new(gtk::Orientation::Vertical, 4);
                details.set_margin_start(18);
                if !input.is_null() {
                    let pretty = serde_json::to_string_pretty(input).unwrap_or_default();
                    details.pack_start(
                        &label(&cut_chars(&pretty, TOOL_TEXT_CHARS), "glc-mono"),
                        false,
                        false,
                        0,
                    );
                }
                let output = label("", "glc-mono");
                add_class(&output, "glc-chat-tool-output");
                output.set_no_show_all(true);
                details.pack_start(&output, false, false, 0);
                exp.add(&details);
                self.append(&exp);
                live.tools.insert(id.clone(), ToolRow { status, output });
            }
            AgentEvent::ToolEnd { id, output, error } => {
                if let Some(row) = live.tools.get(id) {
                    row.status.set_text(if *error { "✗" } else { "✓" });
                    set_class(&row.status, "glc-chat-tool-failed", *error);
                    if !output.trim().is_empty() {
                        row.output
                            .set_text(&cut_chars(output.trim_end(), TOOL_TEXT_CHARS));
                        row.output.show();
                    }
                }
            }
            AgentEvent::Log { text } => self.append(&label(text, "glc-dim")),
            AgentEvent::Finished(outcome) => {
                if let Some(l) = live.streaming.take() {
                    // A run that ended mid-message keeps what was written.
                    l.set_text(&l.text());
                }
                for row in live.tools.values() {
                    if row.status.text() == "…" {
                        row.status.set_text("–");
                    }
                }
                // Ids repeat across turns (Codex numbers its items from 0 in every turn).
                live.tools.clear();
                self.append(&self.outcome_label(app, outcome));
            }
        }
    }

    fn outcome_label(&self, app: &App, outcome: &RunOutcome) -> gtk::Label {
        let t = |k: &str| app.state.borrow().l10n.t(k);
        if outcome.stopped {
            return label(&t("ai-chat-stopped"), "glc-dim");
        }
        if let Some(err) = &outcome.error {
            let l = label(err, "glc-chat-error");
            return l;
        }
        let u = &outcome.usage;
        let mut text = app.state.borrow().l10n.t_args(
            "ai-chat-usage",
            &[("in", &tokens(u.tokens_in)), ("out", &tokens(u.tokens_out))],
        );
        if let Some(cost) = u.cost_usd {
            text.push_str(&format!(" · ${cost:.3}"));
        }
        let l = label(&text, "glc-dim");
        l.set_selectable(false);
        l
    }

    fn scroll_to_end(&self) {
        let adj = self.scroll.vadjustment();
        glib::idle_add_local_once(move || {
            adj.set_value(adj.upper() - adj.page_size());
        });
    }

    /// Whether the transcript is scrolled to its end, so new output should keep it there.
    fn following(&self) -> bool {
        let adj = self.scroll.vadjustment();
        adj.value() + adj.page_size() >= adj.upper() - 40.0
    }

    /// What `event` says the agent is doing, for the activity line.
    fn activity_of(app: &App, event: &AgentEvent) -> Option<String> {
        let text = match event {
            AgentEvent::ToolStart { verb, target, .. } => {
                format!(
                    "{} {target}",
                    app.state
                        .borrow()
                        .l10n
                        .t(&format!("ai-tool-{}", verb_id(*verb)))
                )
            }
            AgentEvent::Thinking { .. } => app.state.borrow().l10n.t("ai-chat-thinking"),
            AgentEvent::TextDelta { .. } | AgentEvent::Text { .. } => {
                app.state.borrow().l10n.t("ai-chat-writing")
            }
            _ => return None,
        };
        Some(text)
    }

    // ---- Turns -----------------------------------------------------------------------

    fn input_text(&self) -> String {
        let Some(buf) = self.input.buffer() else {
            return String::new();
        };
        let (s, e) = buf.bounds();
        buf.text(&s, &e, false)
            .map(|t| t.trim().to_string())
            .unwrap_or_default()
    }

    /// Sends the typed message: to the shown conversation, or to a new one with the chosen
    /// settings (in a new worktree when asked).
    fn send(&self, app: &Rc<App>) {
        let text = self.input_text();
        if text.is_empty() || self.worktree_busy.get() {
            return;
        }
        // Agent CLIs read repository-defined hooks and config and run tools in the project.
        if !app.require_trust("AI agent") {
            return;
        }
        if app.state.borrow().ai_sessions.offline_mode {
            app.set_status_notice(&app.t("ai-offline-blocked"));
            return;
        }
        if let Some(session) = self.selected_session() {
            if self.running.borrow().contains_key(&session.borrow().id) {
                return;
            }
            self.start_turn(app, session, &text);
            return;
        }
        let harness = self.harness();
        if agent_run::find_harness(harness).is_none() {
            let msg = app.t_args("ai-not-installed-warn", &[("bin", harness.binary_name())]);
            app.set_status_notice(&msg);
            return;
        }
        let root = app.state.borrow().workspace_root.clone();
        let mut session = ChatSession::new(new_session_id(), harness, root.clone());
        session.model = self.model();
        session.effort = self.effort();
        session.access = self.access();
        if !self.worktree_check.is_active() {
            self.add_session(app, session, &text);
            return;
        }
        // `git worktree add` checks out the whole tree: off the UI thread, with sending and
        // the input locked meanwhile.
        self.worktree_busy.set(true);
        self.sync_controls(app);
        let title = text.lines().next().unwrap_or_default().to_string();
        let wt_root = root.clone();
        super::bg::run(
            app,
            move || create_agent_worktree(&wt_root, &title),
            move |app, res| {
                let chat = &app.panels.agents_panel.chat;
                chat.worktree_busy.set(false);
                chat.sync_controls(app);
                // The window moved to another project meanwhile: this chat belongs to none.
                if chat.loaded_root.borrow().as_deref() != Some(root.as_path()) {
                    return;
                }
                match res {
                    Ok((dir, branch)) => {
                        session.cwd = dir;
                        session.branch = Some(branch);
                    }
                    Err(WorktreeSetupError::NotARepo) => {
                        app.set_status_notice(&app.t("ai-worktree-not-git"));
                    }
                    Err(WorktreeSetupError::Git(e)) => {
                        app.set_status_notice(
                            &app.t_args("ai-worktree-fallback", &[("error", &e)]),
                        );
                    }
                }
                chat.add_session(app, session, &text);
            },
        );
    }

    fn add_session(&self, app: &Rc<App>, session: ChatSession, text: &str) {
        let id = session.id.clone();
        let session = Rc::new(RefCell::new(session));
        self.sessions.borrow_mut().insert(0, Rc::clone(&session));
        *self.selected.borrow_mut() = Some(id);
        self.show_session(app);
        self.start_turn(app, session, text);
    }

    fn start_turn(&self, app: &Rc<App>, session: SessionRef, text: &str) {
        let harness = session.borrow().harness;
        let Some(program) = agent_run::find_harness(harness) else {
            let msg = app.t_args("ai-not-installed-warn", &[("bin", harness.binary_name())]);
            app.set_status_notice(&msg);
            return;
        };
        let spec = session.borrow_mut().next_turn(text);
        let id = session.borrow().id.clone();
        let store = self.store.borrow().clone();
        let save = |s: &ChatSession| {
            if let Some(store) = &store {
                if let Err(e) = store.save(s) {
                    app.set_status_notice(
                        &app.t_args("ai-chat-save-failed", &[("error", &e.to_string())]),
                    );
                }
            }
        };
        self.add_user(text);
        self.empty_lbl.set_visible(false);
        self.scroll_to_end();
        if let Some(buf) = self.input.buffer() {
            buf.set_text("");
        }
        let rx = match agent_run::start(&spec, &program) {
            Ok((run, rx)) => {
                self.running.borrow_mut().insert(
                    id.clone(),
                    RunningTurn {
                        run,
                        session: Rc::clone(&session),
                        store: store.clone(),
                        activity: app.t("ai-chat-working"),
                    },
                );
                rx
            }
            Err(e) => {
                let outcome = RunOutcome {
                    error: Some(format!("{}: {e}", program.display())),
                    ..Default::default()
                };
                let ev = AgentEvent::Finished(outcome);
                session.borrow_mut().record(&ev);
                self.add_event(app, &ev, &spec.cwd);
                save(&session.borrow());
                self.fill_chats_combo(app);
                return;
            }
        };
        save(&session.borrow());
        self.fill_chats_combo(app);
        self.sync_controls(app);
        pump(app, session, store, rx);
    }

    /// Handles an event of a running turn of `session`.
    fn on_event(&self, app: &Rc<App>, session: &SessionRef, event: &AgentEvent) {
        let activity = Self::activity_of(app, event);
        if let Some(text) = &activity {
            if let Some(turn) = self.running.borrow_mut().get_mut(&session.borrow().id) {
                turn.activity = text.clone();
            }
        }
        // The very conversation must be shown, not a copy reloaded after a project switch.
        let shown = self
            .selected_session()
            .is_some_and(|s| Rc::ptr_eq(&s, session));
        if !shown {
            return;
        }
        let follow = self.following();
        let cwd = session.borrow().cwd.clone();
        self.add_event(app, event, &cwd);
        if let Some(text) = activity {
            self.activity_lbl.set_text(&text);
        }
        if follow {
            self.scroll_to_end();
        }
    }

    fn turn_ended(&self, app: &Rc<App>, session: &SessionRef) {
        let id = session.borrow().id.clone();
        self.running.borrow_mut().remove(&id);
        // A copy loaded from disk while the turn ran (the window left the project and came
        // back) is older than what the turn recorded: the turn's conversation replaces it.
        let mut replaced = false;
        for s in self.sessions.borrow_mut().iter_mut() {
            let same_id = s.borrow().id == id;
            if same_id && !Rc::ptr_eq(s, session) {
                *s = Rc::clone(session);
                replaced = true;
            }
        }
        if replaced && self.selected.borrow().as_deref() == Some(id.as_str()) {
            self.show_session(app);
            return;
        }
        self.fill_chats_combo(app);
        self.sync_controls(app);
    }

    fn stop(&self) {
        if let Some(s) = self.selected_session() {
            if let Some(turn) = self.running.borrow().get(&s.borrow().id) {
                turn.run.stop();
            }
        }
    }

    /// Ends every running turn at once and saves its conversation, for when GLCode exits.
    pub fn stop_all_now(&self) {
        let running: Vec<RunningTurn> = self.running.borrow_mut().drain().map(|(_, t)| t).collect();
        for turn in running {
            turn.run.terminate();
            turn.session
                .borrow_mut()
                .record(&AgentEvent::Finished(RunOutcome {
                    stopped: true,
                    ..Default::default()
                }));
            if let Some(store) = &turn.store {
                let _ = store.save(&turn.session.borrow());
            }
        }
    }

    fn delete_selected(&self, app: &Rc<App>) {
        let Some(session) = self.selected_session() else {
            return;
        };
        let id = session.borrow().id.clone();
        let running = self.running.borrow().contains_key(&id);
        if running || !session.borrow().entries.is_empty() {
            let title = session.borrow().title.clone();
            let detail = app.t_args("ai-chat-delete-detail", &[("title", &title)]);
            if !super::git_dialogs::confirm_git(
                app,
                &app.t("ai-chat-delete-title"),
                &detail,
                &app.t("ai-chat-delete"),
                true,
            ) {
                return;
            }
        }
        if let Some(turn) = self.running.borrow_mut().remove(&id) {
            turn.run.stop();
            self.deleted.borrow_mut().insert(id.clone());
        }
        if let Some(store) = self.store.borrow().as_ref() {
            if let Err(e) = store.delete(&id) {
                app.set_status_notice(
                    &app.t_args("ai-chat-save-failed", &[("error", &e.to_string())]),
                );
            }
        }
        self.sessions.borrow_mut().retain(|s| s.borrow().id != id);
        *self.selected.borrow_mut() = None;
        self.show_session(app);
    }

    /// Removes the worktree of the shown conversation (asking first when it has changes);
    /// the conversation goes on in the project.
    fn remove_worktree(&self, app: &Rc<App>) {
        let Some(session) = self.selected_session() else {
            return;
        };
        if session.borrow().branch.is_none() {
            return;
        }
        let wt = session.borrow().cwd.clone();
        let root = app.state.borrow().workspace_root.clone();
        let store = self.store.borrow().clone();
        self.worktree_busy.set(true);
        self.sync_controls(app);
        let project_root = root.clone();
        let on_done = move |app: &Rc<App>, removed: bool| {
            let chat = &app.panels.agents_panel.chat;
            chat.worktree_busy.set(false);
            // Deleting the chat is locked meanwhile; after a project switch it is still saved to
            // the project it belongs to.
            if removed {
                {
                    let mut s = session.borrow_mut();
                    s.cwd = root;
                    s.branch = None;
                    // The CLI's session belongs to the removed directory.
                    s.cli_session = None;
                }
                if let Some(store) = &store {
                    let _ = store.save(&session.borrow());
                }
            }
            chat.sync_controls(app);
        };
        super::agents_panel::remove_worktree_after_confirm(app, project_root, wt, on_done);
    }

    pub fn connect(&self, app: &Rc<App>) {
        {
            let app = Rc::clone(app);
            self.send_btn
                .connect_clicked(move |_| chat(&app).send(&app));
        }
        {
            let app = Rc::clone(app);
            self.stop_btn.connect_clicked(move |_| chat(&app).stop());
        }
        {
            let app = Rc::clone(app);
            self.input.connect_key_press_event(move |view, ev| {
                let key = ev.keyval();
                let enter =
                    key == gdk::keys::constants::Return || key == gdk::keys::constants::KP_Enter;
                if !enter || ev.state().contains(gdk::ModifierType::SHIFT_MASK) {
                    return glib::Propagation::Proceed;
                }
                // An input method composing text takes Enter to confirm it.
                if !view.im_context_filter_keypress(ev) {
                    chat(&app).send(&app);
                }
                glib::Propagation::Stop
            });
        }
        {
            let app = Rc::clone(app);
            self.new_btn.connect_clicked(move |_| {
                let c = chat(&app);
                *c.selected.borrow_mut() = None;
                c.show_session(&app);
                c.input.grab_focus();
            });
        }
        {
            let app = Rc::clone(app);
            self.chats_combo.connect_changed(move |combo| {
                let c = chat(&app);
                if c.syncing.get() {
                    return;
                }
                *c.selected.borrow_mut() = combo
                    .active_id()
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty());
                c.show_session(&app);
            });
        }
        {
            let app = Rc::clone(app);
            self.harness_combo.connect_changed(move |_| {
                let c = chat(&app);
                if c.syncing.get() {
                    return;
                }
                let harness = c.harness();
                c.syncing.set(true);
                if let Some(entry) = c.model_entry() {
                    entry.set_text("");
                }
                c.fill_models(harness);
                c.syncing.set(false);
                c.load_models_async(&app, harness);
            });
        }
        {
            let app = Rc::clone(app);
            self.model_combo
                .connect_changed(move |_| chat(&app).settings_changed());
        }
        {
            let app = Rc::clone(app);
            self.effort_combo
                .connect_changed(move |_| chat(&app).settings_changed());
        }
        {
            let app = Rc::clone(app);
            self.access_combo
                .connect_changed(move |_| chat(&app).settings_changed());
        }
        {
            let app = Rc::clone(app);
            self.delete_btn
                .connect_clicked(move |_| chat(&app).delete_selected(&app));
        }
        {
            let app = Rc::clone(app);
            self.remove_wt_btn
                .connect_clicked(move |_| chat(&app).remove_worktree(&app));
        }
    }
}

pub(super) fn verb_id(verb: ToolVerb) -> &'static str {
    match verb {
        ToolVerb::Run => "run",
        ToolVerb::Read => "read",
        ToolVerb::Edit => "edit",
        ToolVerb::Write => "write",
        ToolVerb::Search => "search",
        ToolVerb::List => "list",
        ToolVerb::Fetch => "fetch",
        ToolVerb::Browse => "browse",
        ToolVerb::Plan => "plan",
        ToolVerb::Delegate => "delegate",
        ToolVerb::Other => "other",
    }
}

/// Delivers the events of a running turn on the main loop, records them in `session` and
/// saves it when the turn ends, whether or not the conversation is still shown.
fn pump(
    app: &Rc<App>,
    session: SessionRef,
    store: Option<ChatStore>,
    rx: mpsc::Receiver<AgentEvent>,
) {
    let app = Rc::clone(app);
    glib::timeout_add_local(Duration::from_millis(40), move || {
        for _ in 0..EVENTS_PER_TICK {
            let event = match rx.try_recv() {
                Ok(ev) => ev,
                Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    app.panels.agents_panel.chat.turn_ended(&app, &session);
                    return glib::ControlFlow::Break;
                }
            };
            session.borrow_mut().record(&event);
            let chat = &app.panels.agents_panel.chat;
            chat.on_event(&app, &session, &event);
            if matches!(event, AgentEvent::Finished(_)) {
                let deleted = chat.deleted.borrow_mut().remove(&session.borrow().id);
                if let (Some(store), false) = (&store, deleted) {
                    if let Err(e) = store.save(&session.borrow()) {
                        app.set_status_notice(
                            &app.t_args("ai-chat-save-failed", &[("error", &e.to_string())]),
                        );
                    }
                }
                chat.turn_ended(&app, &session);
                return glib::ControlFlow::Break;
            }
        }
        glib::ControlFlow::Continue
    });
}
