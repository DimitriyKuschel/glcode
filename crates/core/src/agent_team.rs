//! A team of agents working through a kanban board.
//!
//! The team ([`TeamAgent`]: name, role, CLI, model, effort, access, own instructions) is kept
//! in the user's settings and shared by every project; each project has its own [`Board`] of
//! tasks, kept in GLCode's data directory ([`BoardStore`]). This module holds the model, the
//! prompts and the rules that pick who works on what; running the agents is up to the GUI.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent_run::{Access, Effort};
use crate::agents::HarnessKind;

/// What an agent does on the team.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Splits a goal into tasks.
    Lead,
    /// Implements tasks.
    Developer,
    /// Reviews finished tasks before they are merged.
    Reviewer,
    /// Writes and runs tests.
    Tester,
}

impl Role {
    pub const ALL: [Role; 4] = [Role::Lead, Role::Developer, Role::Reviewer, Role::Tester];

    pub fn id(self) -> &'static str {
        match self {
            Role::Lead => "lead",
            Role::Developer => "developer",
            Role::Reviewer => "reviewer",
            Role::Tester => "tester",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.id() == id)
    }

    /// The opening of every prompt for an agent in this role.
    pub fn instructions(self) -> &'static str {
        match self {
            Role::Lead => {
                "You are the team lead. You turn a goal into small, independently verifiable \
                 tasks with clear acceptance criteria that several developers can work on at \
                 the same time. You respect the existing codebase and its conventions."
            }
            Role::Developer => {
                "You are a software developer on a team. You implement the task you are given, \
                 completely and with tests where the project has them, following the existing \
                 code's conventions. You change only what the task needs."
            }
            Role::Reviewer => {
                "You are the code reviewer of a team. You check that a change does what its \
                 task asks, is correct, safe and maintainable, and fits the codebase. You report \
                 real problems, not style preferences."
            }
            Role::Tester => {
                "You are the tester of a team. You write and run tests that show the task's \
                 acceptance criteria hold, and fix what they reveal in the tests' scope."
            }
        }
    }
}

/// A member of the team.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamAgent {
    /// Stable id, kept by tasks assigned to the agent.
    pub id: String,
    pub name: String,
    pub role: Role,
    pub harness: HarnessKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub access: Access,
    /// The user's own instructions for this agent ("prefer TypeScript and Vitest").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
}

/// Where a task stands; the columns of the board.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Backlog,
    Todo,
    InProgress,
    Review,
    Done,
    Failed,
}

impl TaskStatus {
    /// The board's columns, left to right.
    pub const COLUMNS: [TaskStatus; 6] = [
        TaskStatus::Backlog,
        TaskStatus::Todo,
        TaskStatus::InProgress,
        TaskStatus::Review,
        TaskStatus::Done,
        TaskStatus::Failed,
    ];

    pub fn id(self) -> &'static str {
        match self {
            TaskStatus::Backlog => "backlog",
            TaskStatus::Todo => "todo",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::Review => "review",
            TaskStatus::Done => "done",
            TaskStatus::Failed => "failed",
        }
    }
}

/// An entry of a task's history: review comments, failures, merges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskNote {
    /// Unix time in seconds.
    pub at: i64,
    /// An agent's name, or "GLCode".
    pub author: String,
    pub text: String,
}

/// A card on the board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    /// `T-1`, `T-2`, …
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub acceptance: Vec<String>,
    /// Who should do it.
    pub role: Role,
    /// Keys of tasks that must be done first.
    #[serde(default)]
    pub deps: Vec<String>,
    pub status: TaskStatus,
    /// Id of the agent working on it (kept for the next attempt and the review's changes).
    #[serde(default)]
    pub assignee: Option<String>,
    /// The task's branch and worktree, once work started.
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    /// The assignee's CLI session, resumed when the task comes back from review.
    #[serde(default)]
    pub cli_session: Option<String>,
    /// Failed runs so far.
    #[serde(default)]
    pub attempts: u32,
    /// Times the review sent it back.
    #[serde(default)]
    pub review_rounds: u32,
    /// What the last review (or a failed merge) asks the developer to change; cleared when the
    /// work goes to review again.
    #[serde(default)]
    pub review_comments: Vec<String>,
    /// Append-only history: who did what.
    #[serde(default)]
    pub notes: Vec<TaskNote>,
}

impl Task {
    pub fn note(&mut self, author: &str, text: impl Into<String>) {
        self.notes.push(TaskNote {
            at: chrono::Utc::now().timestamp(),
            author: author.into(),
            text: text.into(),
        });
    }
}

/// A task to create, as the lead plans it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTask {
    pub title: String,
    pub description: String,
    pub acceptance: Vec<String>,
    /// Developer or tester: reviewing is a column of the board, not a task.
    pub role: Role,
    pub deps: Vec<PlanDep>,
}

/// A dependency of a planned task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanDep {
    /// 1-based position of another task in the same plan.
    Position(usize),
    /// Key of a task on the board.
    Key(String),
}

impl PlannedTask {
    /// Reads one task of the lead's JSON leniently: models write `null` for empty fields,
    /// capitalise roles and quote numbers.
    fn from_json(v: &Value) -> Self {
        let text = |key: &str| v[key].as_str().unwrap_or_default().trim().to_string();
        let strings = |key: &str| -> Vec<Value> { v[key].as_array().cloned().unwrap_or_default() };
        let role = Role::from_id(&text("role").to_ascii_lowercase())
            .filter(|r| *r == Role::Tester)
            .unwrap_or(Role::Developer);
        let deps = strings("deps")
            .iter()
            .filter_map(|d| match d {
                Value::Number(n) => n.as_u64().map(|n| PlanDep::Position(n as usize)),
                Value::String(s) => Some(match s.trim().parse::<usize>() {
                    Ok(n) => PlanDep::Position(n),
                    Err(_) => PlanDep::Key(s.trim().to_string()),
                }),
                _ => None,
            })
            .collect();
        Self {
            title: text("title"),
            description: text("description"),
            acceptance: strings("acceptance")
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_string)
                .collect(),
            role,
            deps,
        }
    }
}

/// A project's board.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Board {
    /// The goal the lead planned last.
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub tasks: Vec<Task>,
    /// Number of the last task key handed out.
    #[serde(default)]
    pub last_key: u32,
}

impl Board {
    /// Adds a task to `status` and returns its key.
    pub fn add_task(
        &mut self,
        title: impl Into<String>,
        description: impl Into<String>,
        role: Role,
        status: TaskStatus,
    ) -> String {
        self.last_key += 1;
        let key = format!("T-{}", self.last_key);
        self.tasks.push(Task {
            key: key.clone(),
            title: title.into(),
            description: description.into(),
            acceptance: Vec::new(),
            role,
            deps: Vec::new(),
            status,
            assignee: None,
            branch: None,
            worktree: None,
            cli_session: None,
            attempts: 0,
            review_rounds: 0,
            review_comments: Vec::new(),
            notes: Vec::new(),
        });
        key
    }

    /// Adds the lead's plan to To do and returns the new keys. Tasks without a title are
    /// skipped (positions still count them); dependencies name earlier tasks of the plan by
    /// position or tasks of the board by key, so they cannot form a cycle; others are dropped.
    pub fn add_plan(&mut self, plan: &[PlannedTask]) -> Vec<String> {
        let first = self.last_key + 1;
        // Keys by position, decided up front so dependencies can point forward too.
        let mut next = first;
        let slots: Vec<Option<String>> = plan
            .iter()
            .map(|p| {
                (!p.title.trim().is_empty()).then(|| {
                    let key = format!("T-{next}");
                    next += 1;
                    key
                })
            })
            .collect();
        let mut keys = Vec::new();
        for (index, (planned, slot)) in plan.iter().zip(&slots).enumerate() {
            let Some(own) = slot else { continue };
            let mut deps: Vec<String> = Vec::new();
            for dep in &planned.deps {
                let key = match dep {
                    PlanDep::Position(n) => n
                        .checked_sub(1)
                        .filter(|i| *i < index)
                        .and_then(|i| slots[i].clone()),
                    PlanDep::Key(k) => self.task(k).map(|_| k.clone()),
                };
                if let Some(k) = key.filter(|k| k != own && !deps.contains(k)) {
                    deps.push(k);
                }
            }
            let key = self.add_task(
                planned.title.trim(),
                planned.description.trim(),
                planned.role,
                TaskStatus::Todo,
            );
            debug_assert_eq!(&key, own);
            if let Some(task) = self.task_mut(&key) {
                task.acceptance = planned.acceptance.clone();
                task.deps = deps;
            }
            keys.push(key);
        }
        keys
    }

    pub fn task(&self, key: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.key == key)
    }

    pub fn task_mut(&mut self, key: &str) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.key == key)
    }

    /// A task in To do whose dependencies are all done.
    pub fn is_ready(&self, task: &Task) -> bool {
        task.status == TaskStatus::Todo
            && task
                .deps
                .iter()
                .all(|d| self.task(d).is_none_or(|t| t.status == TaskStatus::Done))
    }
}

/// Which idle agent takes which ready task: `(task key, agent id)` pairs. An agent takes one
/// task at a time. Tasks coming back to an idle previous assignee (review changes, a retry) go
/// to that agent first, keeping its context; the others, in board order, go to an agent of
/// their role, else a developer, else the lead. Reviewers do not implement tasks.
pub fn next_assignments(
    board: &Board,
    team: &[TeamAgent],
    busy: &HashSet<String>,
) -> Vec<(String, String)> {
    let mut taken: HashSet<&str> = busy.iter().map(String::as_str).collect();
    let ready: Vec<&Task> = board.tasks.iter().filter(|t| board.is_ready(t)).collect();
    let mut out = Vec::new();
    let mut assigned: HashSet<&str> = HashSet::new();
    for task in &ready {
        let Some(id) = task.assignee.as_deref() else {
            continue;
        };
        let back = team
            .iter()
            .find(|a| a.id == id && a.role != Role::Reviewer && !taken.contains(id));
        if let Some(agent) = back {
            taken.insert(agent.id.as_str());
            assigned.insert(task.key.as_str());
            out.push((task.key.clone(), agent.id.clone()));
        }
    }
    for task in ready.iter().filter(|t| !assigned.contains(t.key.as_str())) {
        let pick = [task.role, Role::Developer, Role::Lead]
            .iter()
            .find_map(|role| {
                team.iter().find(|a| {
                    a.role == *role && a.role != Role::Reviewer && !taken.contains(a.id.as_str())
                })
            });
        if let Some(agent) = pick {
            taken.insert(agent.id.as_str());
            out.push((task.key.clone(), agent.id.clone()));
        }
    }
    out
}

fn reviews(agent: &TeamAgent, author: &str) -> bool {
    matches!(agent.role, Role::Reviewer | Role::Tester) && agent.id != author
}

/// An idle reviewer for work by `author`: a reviewer, else a tester, never the author.
pub fn pick_reviewer<'a>(
    team: &'a [TeamAgent],
    busy: &HashSet<String>,
    author: &str,
) -> Option<&'a TeamAgent> {
    [Role::Reviewer, Role::Tester].iter().find_map(|role| {
        team.iter()
            .find(|a| a.role == *role && reviews(a, author) && !busy.contains(&a.id))
    })
}

/// Whether anyone on the team can review work by `author`: if not, it merges unreviewed.
pub fn can_review(team: &[TeamAgent], author: &str) -> bool {
    team.iter().any(|a| reviews(a, author))
}

fn agent_preamble(agent: &TeamAgent) -> String {
    let mut p = format!("{}\n", agent.role.instructions());
    if !agent.instructions.trim().is_empty() {
        p.push_str(&format!(
            "\nYour own guidelines:\n{}\n",
            agent.instructions.trim()
        ));
    }
    p
}

/// Asks the lead to split `goal` into tasks, given the roles on the team and the tasks already
/// on the board.
pub fn plan_prompt(lead: &TeamAgent, goal: &str, team: &[TeamAgent], board: &Board) -> String {
    let mut p = agent_preamble(lead);
    p.push_str(&format!("\nThe goal:\n{}\n", goal.trim()));
    let roles = if team.iter().any(|a| a.role == Role::Tester) {
        "developer, tester"
    } else {
        "developer"
    };
    p.push_str(&format!("\nTasks can go to these roles: {roles}.\n"));
    let takers = team.iter().filter(|a| a.role != Role::Reviewer).count();
    p.push_str(&format!(
        "GLCode runs up to {takers} tasks at a time, each in its own git worktree and branch \
         made from the team branch; it commits the work and, after review, merges it into the \
         team branch: plan no branch, worktree, commit or merge steps. A task starts only when \
         all its deps are done, and everything that depends on it waits, so add a dep only \
         where a task cannot start without another's result, and keep tasks that others wait \
         for small.\n"
    ));
    let open: Vec<&Task> = board
        .tasks
        .iter()
        .filter(|t| t.status != TaskStatus::Failed)
        .collect();
    if !open.is_empty() {
        p.push_str("\nTasks already on the board (do not repeat them):\n");
        for t in open {
            p.push_str(&format!("- {} [{}] {}\n", t.key, t.status.id(), t.title));
        }
    }
    p.push_str(
        "\nRead the code as much as you need, but change nothing. Split the goal into small \
         tasks one developer can finish and verify in one session. Answer with only a JSON \
         object, no other text:\n\
         {\"tasks\": [{\"title\": \"…\", \"description\": \"what to do and where\", \
         \"acceptance\": [\"checkable criterion\"], \"role\": \"developer\", \
         \"deps\": []}]}\n\
         `role` is one of the roles above. `deps` lists tasks that must be done first: \
         earlier tasks of your list by number (1 is the first) or board tasks by key (\"T-3\").\n",
    );
    p
}

/// The first JSON object in `text` that has `key`, wherever it starts: in a fence, after
/// prose, or after other braces (code the answer quotes).
fn json_with(text: &str, key: &str) -> Option<Value> {
    text.match_indices('{').find_map(|(i, _)| {
        let mut values = serde_json::Deserializer::from_str(&text[i..]).into_iter::<Value>();
        match values.next() {
            Some(Ok(v)) if v.get(key).is_some() => Some(v),
            _ => None,
        }
    })
}

/// The tasks of the lead's answer to [`plan_prompt`].
pub fn parse_plan(text: &str) -> Result<Vec<PlannedTask>, String> {
    let v = json_with(text, "tasks").ok_or("the lead's answer has no JSON plan")?;
    let tasks: Vec<PlannedTask> = v["tasks"]
        .as_array()
        .ok_or("the plan's tasks are not a list")?
        .iter()
        .map(PlannedTask::from_json)
        .collect();
    if tasks.iter().all(|t| t.title.is_empty()) {
        return Err("the plan has no tasks".into());
    }
    Ok(tasks)
}

fn task_brief(task: &Task) -> String {
    let mut p = format!("{}: {}\n", task.key, task.title);
    if !task.description.trim().is_empty() {
        p.push_str(&format!("\n{}\n", task.description.trim()));
    }
    if !task.acceptance.is_empty() {
        p.push_str("\nAcceptance criteria:\n");
        for a in &task.acceptance {
            p.push_str(&format!("- {a}\n"));
        }
    }
    p
}

/// Asks `agent` to do `task` in its worktree; after a review asked for changes, lists them.
pub fn work_prompt(agent: &TeamAgent, task: &Task, goal: &str) -> String {
    let mut p = agent_preamble(agent);
    if !goal.trim().is_empty() {
        p.push_str(&format!("\nThe team's goal: {}\n", goal.trim()));
    }
    p.push_str(&format!("\nYour task:\n{}", task_brief(task)));
    if !task.review_comments.is_empty() {
        p.push_str("\nThe review asked for these changes:\n");
        for c in &task.review_comments {
            p.push_str(&format!("- {c}\n"));
        }
    }
    let branch = task.branch.as_deref().unwrap_or("its own branch");
    p.push_str(&format!(
        "\nYou work in a git worktree of the project on {branch}; stay inside it. Do not commit: \
         GLCode commits your changes when you finish. End with a short summary of what you \
         changed and how you checked it.\n"
    ));
    p
}

/// Longest diff put into a review prompt.
const MAX_REVIEW_DIFF_BYTES: usize = 48 * 1024;

/// Asks `reviewer` to judge the change `diff` made for `task`.
pub fn review_prompt(reviewer: &TeamAgent, task: &Task, diff: &str) -> String {
    let mut p = agent_preamble(reviewer);
    p.push_str(&format!("\nThe task:\n{}", task_brief(task)));
    let mut cut = diff.len().min(MAX_REVIEW_DIFF_BYTES);
    while !diff.is_char_boundary(cut) {
        cut -= 1;
    }
    p.push_str("\nThe change (git diff against the team branch):\n```diff\n");
    p.push_str(&diff[..cut]);
    if !diff[..cut].ends_with('\n') {
        p.push('\n');
    }
    if cut < diff.len() {
        p.push_str("… (cut; read the changed files in this directory for the rest)\n");
    }
    p.push_str(
        "```\n\nThis directory holds the changed code. You may read its files; change nothing. Answer \
         with only a JSON object, no other text:\n\
         {\"verdict\": \"approve\" or \"changes\", \"comments\": [\"what must change and \
         where\"]}\n\
         Approve when the task is done and nothing must change; minor suggestions do not \
         block it.\n",
    );
    p
}

/// A reviewer's decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Approve,
    Changes(Vec<String>),
}

/// The reviewer's answer to [`review_prompt`]. An answer without a readable verdict asks for
/// changes, quoting it, rather than merging unchecked work.
pub fn parse_review(text: &str) -> Verdict {
    let quoted = || {
        let t = text.trim();
        vec![if t.is_empty() {
            "The review gave no answer.".to_string()
        } else {
            t.to_string()
        }]
    };
    let Some(v) = json_with(text, "verdict") else {
        return Verdict::Changes(quoted());
    };
    let comments: Vec<String> = v["comments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .collect();
    match v["verdict"]
        .as_str()
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("approve") | Some("approved") => Verdict::Approve,
        _ if comments.is_empty() => Verdict::Changes(quoted()),
        _ => Verdict::Changes(comments),
    }
}

/// A project's board, as one JSON file in GLCode's data directory.
#[derive(Debug, Clone)]
pub struct BoardStore {
    path: PathBuf,
}

impl BoardStore {
    pub fn for_project(data_dir: &Path, root: &Path) -> Self {
        Self {
            path: data_dir
                .join("agent-boards")
                .join(format!("{}.json", crate::agent_chat::project_key(root))),
        }
    }

    /// The saved board, or an empty one.
    pub fn load(&self) -> Board {
        fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, board: &Board) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(board).map_err(io::Error::other)?;
        glcode_common::write_private(&self.path, &json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, role: Role) -> TeamAgent {
        TeamAgent {
            id: id.into(),
            name: id.to_uppercase(),
            role,
            harness: HarnessKind::ClaudeCode,
            model: None,
            effort: None,
            access: Access::Edits,
            instructions: String::new(),
        }
    }

    fn planned(title: &str, role: Role, deps: Vec<PlanDep>) -> PlannedTask {
        PlannedTask {
            title: title.into(),
            description: format!("do {title}"),
            acceptance: vec!["it works".into()],
            role,
            deps,
        }
    }

    #[test]
    fn plan_adds_tasks_with_dependencies_by_position_and_key() {
        use PlanDep::{Key, Position};
        let mut board = Board::default();
        board.add_task("Existing", "", Role::Developer, TaskStatus::Done);
        let keys = board.add_plan(&[
            planned("Schema", Role::Developer, vec![Position(4)]),
            planned("", Role::Developer, vec![]),
            planned(
                "API",
                Role::Developer,
                vec![
                    Position(1),
                    Key("T-1".into()),
                    Key("T-99".into()),
                    Position(3),
                ],
            ),
            planned(
                "Tests",
                Role::Tester,
                vec![Position(3), Position(3), Position(2), Position(9)],
            ),
        ]);
        assert_eq!(keys, ["T-2", "T-3", "T-4"], "the empty task is skipped");
        assert!(
            board.task("T-2").unwrap().deps.is_empty(),
            "a later task cannot be a dependency: no cycles"
        );
        assert!(board.is_ready(board.task("T-2").unwrap()));
        assert_eq!(
            board.task("T-3").unwrap().deps,
            ["T-2", "T-1"],
            "no self-dependency, no unknown key; positions keep counting the empty task"
        );
        assert_eq!(board.task("T-4").unwrap().deps, ["T-3"], "deduplicated");
        assert_eq!(board.task("T-4").unwrap().role, Role::Tester);
        assert_eq!(board.task("T-3").unwrap().acceptance, ["it works"]);
        assert!(
            !board.is_ready(board.task("T-3").unwrap()),
            "T-2 is not done yet"
        );
    }

    #[test]
    fn assignments_follow_roles_dependencies_and_previous_assignees() {
        let team = [
            agent("lead", Role::Lead),
            agent("dev1", Role::Developer),
            agent("dev2", Role::Developer),
            agent("rev", Role::Reviewer),
            agent("qa", Role::Tester),
        ];
        let mut board = Board::default();
        let a = board.add_task("A", "", Role::Developer, TaskStatus::Todo);
        let b = board.add_task("B", "", Role::Developer, TaskStatus::Todo);
        let c = board.add_task("C", "", Role::Tester, TaskStatus::Todo);
        let d = board.add_task("D", "", Role::Developer, TaskStatus::Todo);
        // B came back from review: it goes to dev1 again, before A takes anyone.
        board.task_mut(&b).unwrap().assignee = Some("dev1".into());
        board.task_mut(&d).unwrap().deps = vec![a.clone()];
        board.add_task("E", "", Role::Developer, TaskStatus::Backlog);

        let got = next_assignments(&board, &team, &HashSet::new());
        assert_eq!(
            got,
            [
                (b.clone(), "dev1".to_string()),
                (a.clone(), "dev2".to_string()),
                (c.clone(), "qa".to_string()),
            ],
            "D waits for A; E is in the backlog"
        );

        // Busy developers: work falls to the lead, never to the reviewer.
        let busy: HashSet<String> = ["dev1", "dev2", "qa"].map(String::from).into();
        let got = next_assignments(&board, &team, &busy);
        assert_eq!(got, [(a, "lead".to_string())]);
    }

    #[test]
    fn reviewers_are_never_the_author() {
        let team = [
            agent("dev", Role::Developer),
            agent("qa", Role::Tester),
            agent("rev", Role::Reviewer),
        ];
        let none = HashSet::new();
        assert_eq!(pick_reviewer(&team, &none, "dev").unwrap().id, "rev");
        let busy: HashSet<String> = ["rev".to_string()].into();
        assert_eq!(pick_reviewer(&team, &busy, "dev").unwrap().id, "qa");
        assert!(pick_reviewer(&team, &busy, "qa").is_none());
        assert!(can_review(&team, "dev"));
        // A tester alone cannot review its own work: it merges unreviewed instead of waiting.
        assert!(!can_review(&team[..2], "qa"));
        assert!(!can_review(&team[..1], "dev"));
    }

    #[test]
    fn parses_plans_leniently() {
        let answer = "Plan below; note `fn x() {}` is fine.\n```JSON\n{\"tasks\":[\
            {\"title\":\"A\",\"description\":null,\"acceptance\":null,\"deps\":null},\
            {\"title\":\" \"},\
            {\"title\":\"B\",\"role\":\"Tester\",\"deps\":[\"1\", 1, \"T-3\", true]},\
            {\"title\":\"C\",\"role\":\"reviewer\"}]}\n```";
        let plan = parse_plan(answer).unwrap();
        assert_eq!(plan.len(), 4, "empty titles keep their position");
        assert_eq!(plan[0].description, "");
        assert!(plan[0].acceptance.is_empty() && plan[0].deps.is_empty());
        assert_eq!(plan[2].role, Role::Tester);
        assert_eq!(
            plan[2].deps,
            [
                PlanDep::Position(1),
                PlanDep::Position(1),
                PlanDep::Key("T-3".into())
            ]
        );
        assert_eq!(plan[3].role, Role::Developer, "no review tasks");
        assert!(parse_plan("no plan here").is_err());
        assert!(parse_plan("{\"tasks\": [{\"title\": \"\"}]}").is_err());
    }

    #[test]
    fn parses_review_verdicts() {
        assert_eq!(
            parse_review("```json\n{\"verdict\":\" Approve \",\"comments\":[]}\n```"),
            Verdict::Approve
        );
        assert_eq!(
            parse_review("The fix `if x {}` is right.\n{\"verdict\":\"approve\"}"),
            Verdict::Approve,
            "braces in prose before the verdict"
        );
        assert_eq!(
            parse_review("{\"verdict\":\"changes\",\"comments\":[\"Handle empty input\", \" \"]}"),
            Verdict::Changes(vec!["Handle empty input".into()])
        );
        assert_eq!(
            parse_review("Looks broken to me"),
            Verdict::Changes(vec!["Looks broken to me".into()])
        );
        assert_eq!(
            parse_review("  "),
            Verdict::Changes(vec!["The review gave no answer.".into()])
        );
    }

    #[test]
    fn work_prompt_carries_role_guidelines_task_and_review_changes() {
        let mut dev = agent("dev", Role::Developer);
        dev.instructions = "Prefer small functions.".into();
        let mut board = Board::default();
        let key = board.add_task(
            "Add login",
            "Form and handler",
            Role::Developer,
            TaskStatus::Todo,
        );
        let task = board.task_mut(&key).unwrap();
        task.acceptance = vec!["Wrong password shows an error".into()];
        task.branch = Some("glcode/task/T-1".into());
        task.note("REV", "Validate the email");
        task.note("GLCode", "Started by DEV");
        task.review_comments = vec!["Validate the email".into()];
        let p = work_prompt(&dev, task, "A login page");
        assert!(p.starts_with(Role::Developer.instructions()));
        assert!(p.contains("Your own guidelines:\nPrefer small functions."));
        assert!(p.contains("The team's goal: A login page"));
        assert!(p.contains(
            "T-1: Add login\n\nForm and handler\n\nAcceptance criteria:\n- Wrong password shows an error"
        ));
        assert!(p.contains("The review asked for these changes:\n- Validate the email\n"));
        assert!(!p.contains("Started by DEV"));
        assert!(p.contains("on glcode/task/T-1"));
    }

    #[test]
    fn prompts_name_the_team_and_cut_long_diffs() {
        let lead = agent("lead", Role::Lead);
        let team = [
            lead.clone(),
            agent("dev", Role::Developer),
            agent("rev", Role::Reviewer),
        ];
        let mut board = Board::default();
        board.add_task("Old", "", Role::Developer, TaskStatus::Done);
        let p = plan_prompt(&lead, "Ship it", &team, &board);
        assert!(p.contains("Tasks can go to these roles: developer."));
        assert!(p.contains("GLCode runs up to 2 tasks at a time"));
        assert!(p.contains("- T-1 [done] Old"));
        assert!(p.contains("\"deps\": []"));

        let task = board.task("T-1").unwrap().clone();
        let diff = "é".repeat(MAX_REVIEW_DIFF_BYTES);
        let r = review_prompt(&team[2], &task, &diff);
        assert!(r.contains("(cut; read the changed files"));
        assert!(r.len() < MAX_REVIEW_DIFF_BYTES + 4096);
        let r = review_prompt(&team[2], &task, "+line without newline");
        assert!(r.contains("+line without newline\n```"));
    }

    #[test]
    fn board_store_round_trips_per_project() {
        let tmp = std::env::temp_dir().join(format!("glcode-boards-{}", std::process::id()));
        let store = BoardStore::for_project(&tmp, Path::new("/work/a"));
        assert_eq!(store.load(), Board::default());
        let mut board = Board {
            goal: "Ship".into(),
            ..Default::default()
        };
        board.add_task("A", "", Role::Developer, TaskStatus::Todo);
        store.save(&board).unwrap();
        assert_eq!(store.load(), board);
        assert_eq!(
            BoardStore::for_project(&tmp, Path::new("/work/b")).load(),
            Board::default()
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn team_round_trips_through_the_settings_file() {
        let mut a = agent("dev", Role::Developer);
        a.model = Some("opus".into());
        a.effort = Some(Effort::High);
        let mut settings = crate::settings::Settings::default();
        settings.ai.team = vec![a, agent("rev", Role::Reviewer)];
        let tmp = std::env::temp_dir().join(format!("glcode-team-{}.toml", std::process::id()));
        settings.save_to(&tmp).unwrap();
        let loaded = crate::settings::Settings::load_layered(Some(&tmp), None);
        assert_eq!(loaded.ai.team, settings.ai.team);
        let _ = fs::remove_file(&tmp);
    }
}
