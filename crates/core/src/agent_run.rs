//! Headless runs of the agent CLIs (Claude Code, Codex CLI, Antigravity CLI, OpenCode) with one
//! event stream for all of them.
//!
//! Each CLI runs in its JSON streaming mode (`claude -p --output-format stream-json`,
//! `codex exec --json`, `agy -p --output-format stream-json`, `opencode run --format json`).
//! A per-CLI parser turns its lines into [`AgentEvent`]s; a run always ends with exactly one
//! [`AgentEvent::Finished`]. A conversation continues in a new run that resumes the CLI's own
//! session ([`RunSpec::resume`] set to the id from [`AgentEvent::Session`]).

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agents::HarnessKind;

/// How hard the model thinks. Each CLI gets its own spelling; `None` in [`RunSpec::effort`]
/// keeps the CLI's default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub const ALL: [Effort; 5] = [
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::Xhigh,
        Effort::Max,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
            Effort::Max => "max",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.id() == id)
    }
}

/// What an agent may do without asking: a headless run cannot answer permission prompts, so the
/// level is fixed before the run starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Read and search only; no edits, no commands that change anything.
    ReadOnly,
    /// Edit files and run commands inside the project (each CLI's own sandbox or auto mode).
    #[default]
    Edits,
    /// No sandbox and no checks.
    Full,
}

impl Access {
    pub const ALL: [Access; 3] = [Access::ReadOnly, Access::Edits, Access::Full];

    pub fn id(self) -> &'static str {
        match self {
            Access::ReadOnly => "read_only",
            Access::Edits => "edits",
            Access::Full => "full",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }
}

/// One headless turn of an agent CLI.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSpec {
    pub harness: HarnessKind,
    pub prompt: String,
    /// Working directory of the agent (the project or its worktree).
    pub cwd: PathBuf,
    /// Model id as the CLI spells it; `None` keeps the CLI's default.
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub access: Access,
    /// The CLI's own session id to continue, from an earlier run's [`AgentEvent::Session`].
    pub resume: Option<String>,
    /// More directories the agent may use besides `cwd`. OpenCode has no such option and
    /// ignores them.
    pub add_dirs: Vec<PathBuf>,
}

impl RunSpec {
    pub fn new(harness: HarnessKind, prompt: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            harness,
            prompt: prompt.into(),
            cwd: cwd.into(),
            model: None,
            effort: None,
            access: Access::default(),
            resume: None,
            add_dirs: Vec::new(),
        }
    }
}

/// Command line of a run: arguments after the program, the prompt on stdin (when the CLI reads
/// it there) and extra environment variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Invocation {
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub env: Vec<(String, String)>,
}

/// Tools a read-only Claude Code run may use without asking (`--permission-mode dontAsk`
/// refuses everything else). A `Bash(cmd:*)` rule allows any arguments, so commands whose
/// arguments alone run programs or write files stay out: `find` (`-exec`, `-delete`), `rg`
/// (`--pre`), `git diff`/`log`/`show` (`--output`).
const CLAUDE_READ_ONLY_TOOLS: &[&str] = &[
    "Read",
    "Glob",
    "Grep",
    "LS",
    "WebFetch",
    "WebSearch",
    "TodoWrite",
    "Bash(git status:*)",
    "Bash(ls:*)",
    "Bash(cat:*)",
    "Bash(head:*)",
    "Bash(tail:*)",
    "Bash(wc:*)",
    "Bash(grep:*)",
];

/// Builds the command line for `spec`.
pub fn invocation(spec: &RunSpec) -> Invocation {
    let mut inv = Invocation::default();
    let args = &mut inv.args;
    let push = |args: &mut Vec<String>, items: &[&str]| {
        args.extend(items.iter().map(|s| s.to_string()));
    };
    match spec.harness {
        HarnessKind::ClaudeCode => {
            push(
                args,
                &[
                    "-p",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--include-partial-messages",
                ],
            );
            if let Some(m) = &spec.model {
                push(args, &["--model", m]);
            }
            if let Some(e) = spec.effort {
                push(args, &["--effort", e.id()]);
            }
            if let Some(id) = &spec.resume {
                push(args, &["--resume", id]);
            }
            match spec.access {
                Access::ReadOnly => {
                    push(args, &["--permission-mode", "dontAsk", "--allowedTools"]);
                    push(args, CLAUDE_READ_ONLY_TOOLS);
                }
                Access::Edits => push(args, &["--permission-mode", "auto"]),
                Access::Full => push(args, &["--permission-mode", "bypassPermissions"]),
            }
            for d in &spec.add_dirs {
                push(args, &["--add-dir", &d.to_string_lossy()]);
            }
            inv.stdin = Some(spec.prompt.clone());
        }
        HarnessKind::CodexCli => {
            push(args, &["exec"]);
            if let Some(id) = &spec.resume {
                push(args, &["resume", id]);
            }
            push(args, &["--json", "--skip-git-repo-check"]);
            if let Some(m) = &spec.model {
                push(args, &["-m", m]);
            }
            if let Some(e) = spec.effort {
                // Codex stops at `xhigh`.
                let e = if e == Effort::Max { Effort::Xhigh } else { e };
                push(args, &["--effort", e.id()]);
            }
            // `-c` works for `exec` and `exec resume` alike (`resume` has no `--sandbox`).
            match spec.access {
                // `approval_policy=never`: with `approvals_reviewer = "auto_review"` in the
                // user's config a request to leave the sandbox would otherwise be approved.
                Access::ReadOnly => push(
                    args,
                    &[
                        "-c",
                        "sandbox_mode=\"read-only\"",
                        "-c",
                        "approval_policy=\"never\"",
                    ],
                ),
                Access::Edits => push(
                    args,
                    &[
                        "-c",
                        "sandbox_mode=\"workspace-write\"",
                        "-c",
                        "sandbox_workspace_write.network_access=true",
                    ],
                ),
                Access::Full => push(args, &["--dangerously-bypass-approvals-and-sandbox"]),
            }
            // A resumed thread keeps its directories; `exec resume` has no `--add-dir`.
            if spec.resume.is_none() {
                for d in &spec.add_dirs {
                    push(args, &["--add-dir", &d.to_string_lossy()]);
                }
            }
            push(args, &["-"]);
            inv.stdin = Some(spec.prompt.clone());
        }
        HarnessKind::AntigravityCli => {
            push(args, &["--output-format", "stream-json"]);
            if let Some(m) = &spec.model {
                push(args, &["--model", m]);
            }
            // Antigravity model ids often carry the effort already (`gemini-3-flash-medium`);
            // passing `--effort` as well is rejected.
            if let Some(e) = spec.effort {
                if !spec.model.as_deref().is_some_and(model_names_effort) {
                    push(args, &["--effort", e.id()]);
                }
            }
            if let Some(id) = &spec.resume {
                push(args, &["--conversation", id]);
            }
            match spec.access {
                Access::ReadOnly => push(args, &["--mode", "plan"]),
                Access::Edits => push(args, &["--mode", "auto"]),
                Access::Full => push(args, &["--dangerously-skip-permissions"]),
            }
            for d in &spec.add_dirs {
                push(args, &["--add-dir", &d.to_string_lossy()]);
            }
            // `-p=<prompt>`: a prompt that starts with `-` stays a value.
            args.push(format!("-p={}", spec.prompt));
        }
        HarnessKind::OpenCode => {
            push(args, &["run", "--format", "json"]);
            if let Some(m) = &spec.model {
                // OpenCode spells the effort as the model's variant: `provider/model#high`.
                match spec.effort {
                    Some(e) if !m.contains('#') => push(args, &["-m", &format!("{m}#{}", e.id())]),
                    _ => push(args, &["-m", m]),
                }
            }
            if let Some(id) = &spec.resume {
                push(args, &["-s", id]);
            }
            if spec.access == Access::ReadOnly {
                inv.env.push((
                    "OPENCODE_CONFIG_CONTENT".into(),
                    r#"{"permission":{"edit":"deny","bash":"deny","webfetch":"allow"}}"#.into(),
                ));
            }
            // Headless runs cannot answer prompts: approve what the permission config allows.
            push(args, &["--auto"]);
            if spec.prompt.starts_with('-') {
                push(args, &["--"]);
            }
            args.push(spec.prompt.clone());
        }
    }
    inv
}

fn model_names_effort(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    ["-low", "-medium", "-high", "-xhigh", "-max"]
        .iter()
        .any(|s| lower.ends_with(s))
}

/// What a tool call does, for compact rows ("edit src/app.rs") and live status lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolVerb {
    Run,
    Read,
    Edit,
    Write,
    Search,
    List,
    Fetch,
    Browse,
    Plan,
    Delegate,
    Other,
}

/// Token counts and cost of a run so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub tokens_in: u64,
    pub tokens_out: u64,
    /// Reported by Claude Code and OpenCode only.
    pub cost_usd: Option<f64>,
}

/// How a run ended.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RunOutcome {
    /// The agent's final answer.
    pub text: String,
    /// Why the run failed, if it did.
    pub error: Option<String>,
    /// The run was stopped by the user.
    pub stopped: bool,
    pub usage: Usage,
}

/// One step of a run, the same for every CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentEvent {
    /// The CLI's session id: pass it as [`RunSpec::resume`] to continue the conversation.
    Session { id: String },
    /// A piece of the answer being written; the complete [`AgentEvent::Text`] follows.
    TextDelta { text: String },
    /// A complete message of the agent.
    Text { text: String },
    /// Reasoning, whole or in pieces; consecutive events belong to one block.
    Thinking { text: String },
    ToolStart {
        id: String,
        name: String,
        verb: ToolVerb,
        /// File, command or query the tool works on, relative to the working directory.
        target: String,
        #[serde(default, skip_serializing_if = "Value::is_null")]
        input: Value,
    },
    ToolEnd {
        id: String,
        output: String,
        error: bool,
    },
    /// Totals of the run so far.
    Usage(Usage),
    /// Diagnostics from the CLI (retries, warnings, lines that are not JSON).
    Log { text: String },
    /// Always the last event of a run.
    Finished(RunOutcome),
}

/// Turns a CLI's output lines into events.
pub trait StreamParser: Send {
    fn line(&mut self, line: &str) -> Vec<AgentEvent>;
    /// Called once the process has exited. `stderr` is the tail of what it printed there: some
    /// CLIs explain a failed run only on stderr and still exit with 0.
    fn finish(&mut self, exit_code: Option<i32>, stderr: &str) -> RunOutcome;
}

/// The parser for `harness`; `cwd` makes tool targets relative.
pub fn parser(harness: HarnessKind, cwd: &Path) -> Box<dyn StreamParser> {
    let cwd = cwd.to_path_buf();
    match harness {
        HarnessKind::ClaudeCode => Box::new(ClaudeParser {
            cwd,
            ..Default::default()
        }),
        HarnessKind::CodexCli => Box::new(CodexParser {
            cwd,
            ..Default::default()
        }),
        HarnessKind::AntigravityCli => Box::new(AntigravityParser {
            cwd,
            ..Default::default()
        }),
        HarnessKind::OpenCode => Box::new(OpenCodeParser {
            cwd,
            ..Default::default()
        }),
    }
}

fn parse_json(line: &str) -> Option<Value> {
    let s = line.trim();
    if !s.starts_with('{') {
        return None;
    }
    serde_json::from_str(s).ok()
}

/// A line that is not JSON: shown as a log line unless blank.
fn non_json(line: &str) -> Vec<AgentEvent> {
    let t = line.trim();
    if t.is_empty() {
        Vec::new()
    } else {
        vec![AgentEvent::Log { text: t.into() }]
    }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn u64_of(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// Tool output or message content as text: a string, a list of content blocks or any JSON.
fn content_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|x| match x {
                Value::String(s) => s.clone(),
                _ if str_of(x, "type") == Some("image") => "[image]".into(),
                _ => str_of(x, "text").map_or_else(|| x.to_string(), str::to_string),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => str_of(v, "text").map_or_else(|| v.to_string(), str::to_string),
        other => other.to_string(),
    }
}

/// Last non-empty line of `stderr`, the usual place for a CLI's reason to fail.
fn stderr_reason(stderr: &str) -> Option<&str> {
    stderr.lines().rev().map(str::trim).find(|l| !l.is_empty())
}

fn exit_error(bin: &str, code: Option<i32>, stderr: &str) -> Option<String> {
    if code == Some(0) {
        return None;
    }
    let status = match code {
        Some(c) => format!("{bin} exited with code {c}"),
        None => format!("{bin} was terminated"),
    };
    Some(match stderr_reason(stderr) {
        Some(reason) => format!("{status}: {reason}"),
        None => status,
    })
}

#[derive(Default)]
struct ClaudeParser {
    cwd: PathBuf,
    last_text: String,
    result: Option<RunOutcome>,
}

impl StreamParser for ClaudeParser {
    fn line(&mut self, line: &str) -> Vec<AgentEvent> {
        let Some(d) = parse_json(line) else {
            return non_json(line);
        };
        let mut out = Vec::new();
        // Messages of sub-agents (the Task tool) carry their parent's tool id: their tool calls
        // are shown, their text is not part of the conversation.
        let sub_agent = d.get("parent_tool_use_id").is_some_and(|p| !p.is_null());
        match str_of(&d, "type") {
            Some("system") if str_of(&d, "subtype") == Some("init") => {
                if let Some(id) = str_of(&d, "session_id") {
                    out.push(AgentEvent::Session { id: id.into() });
                }
            }
            Some("stream_event") if !sub_agent => {
                let e = &d["event"];
                if str_of(e, "type") == Some("content_block_delta") {
                    let delta = &e["delta"];
                    match str_of(delta, "type") {
                        Some("text_delta") => {
                            if let Some(t) = str_of(delta, "text").filter(|t| !t.is_empty()) {
                                out.push(AgentEvent::TextDelta { text: t.into() });
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(t) = str_of(delta, "thinking").filter(|t| !t.is_empty()) {
                                out.push(AgentEvent::Thinking { text: t.into() });
                            }
                        }
                        _ => {}
                    }
                }
            }
            Some("assistant") => {
                // An API error (unknown model, overload) comes as a synthetic assistant message
                // and again as the failed result: shown once, as the run's error.
                let api_error = d.get("error").is_some_and(|e| !e.is_null());
                let blocks = d["message"]["content"].as_array().cloned();
                for c in blocks.unwrap_or_default() {
                    match str_of(&c, "type") {
                        Some("text") if !sub_agent && !api_error => {
                            let text = str_of(&c, "text").unwrap_or_default();
                            if !text.trim().is_empty() {
                                self.last_text = text.into();
                                out.push(AgentEvent::Text { text: text.into() });
                            }
                        }
                        Some("tool_use") => {
                            let name = str_of(&c, "name").unwrap_or("tool");
                            let input = c.get("input").cloned().unwrap_or(Value::Null);
                            let (verb, target) = describe_tool(name, &input, &self.cwd);
                            out.push(AgentEvent::ToolStart {
                                id: str_of(&c, "id").unwrap_or_default().into(),
                                name: name.into(),
                                verb,
                                target,
                                input,
                            });
                        }
                        // Thinking arrived as `thinking_delta` already.
                        _ => {}
                    }
                }
            }
            Some("user") => {
                if let Some(blocks) = d["message"]["content"].as_array() {
                    for c in blocks {
                        if str_of(c, "type") == Some("tool_result") {
                            out.push(AgentEvent::ToolEnd {
                                id: str_of(c, "tool_use_id").unwrap_or_default().into(),
                                output: content_text(&c["content"]),
                                error: c.get("is_error").and_then(Value::as_bool) == Some(true),
                            });
                        }
                    }
                }
            }
            Some("result") => {
                let u = &d["usage"];
                let usage = Usage {
                    tokens_in: u64_of(u, "input_tokens")
                        + u64_of(u, "cache_creation_input_tokens")
                        + u64_of(u, "cache_read_input_tokens"),
                    tokens_out: u64_of(u, "output_tokens"),
                    cost_usd: d.get("total_cost_usd").and_then(Value::as_f64),
                };
                let result = str_of(&d, "result")
                    .map(str::trim)
                    .filter(|t| !t.is_empty());
                let failed = d.get("is_error").and_then(Value::as_bool) == Some(true)
                    || str_of(&d, "subtype").is_some_and(|s| s != "success");
                // A failed turn explains itself in `result` or `errors`; the agent's last
                // message is no reason.
                let error = failed.then(|| {
                    let errors = d["errors"]
                        .as_array()
                        .map(|e| e.iter().map(content_text).collect::<Vec<_>>().join("\n"));
                    result
                        .map(str::to_string)
                        .or(errors.filter(|e| !e.trim().is_empty()))
                        .or(str_of(&d, "subtype").map(str::to_string))
                        .unwrap_or_else(|| "error".into())
                });
                let text = match result {
                    Some(r) if !failed => r.to_string(),
                    _ => self.last_text.clone(),
                };
                out.push(AgentEvent::Usage(usage));
                self.result = Some(RunOutcome {
                    text,
                    error,
                    stopped: false,
                    usage,
                });
            }
            _ => {}
        }
        out
    }

    fn finish(&mut self, exit_code: Option<i32>, stderr: &str) -> RunOutcome {
        self.result.take().unwrap_or_else(|| RunOutcome {
            text: self.last_text.clone(),
            error: exit_error("claude", exit_code, stderr)
                .or_else(|| Some("claude ended without a result".into())),
            ..Default::default()
        })
    }
}

#[derive(Default)]
struct CodexParser {
    cwd: PathBuf,
    last_text: String,
    error: Option<String>,
    usage: Usage,
}

impl StreamParser for CodexParser {
    fn line(&mut self, line: &str) -> Vec<AgentEvent> {
        let Some(d) = parse_json(line) else {
            return non_json(line);
        };
        let mut out = Vec::new();
        let item = &d["item"];
        let item_id = || str_of(item, "id").unwrap_or_default().to_string();
        match str_of(&d, "type") {
            Some("thread.started") => {
                if let Some(id) = str_of(&d, "thread_id") {
                    out.push(AgentEvent::Session { id: id.into() });
                }
            }
            Some("item.started") => match str_of(item, "type") {
                Some("command_execution") => {
                    let command = clean_command(str_of(item, "command").unwrap_or_default());
                    out.push(AgentEvent::ToolStart {
                        id: item_id(),
                        name: "shell".into(),
                        verb: ToolVerb::Run,
                        target: one_line(&command),
                        input: serde_json::json!({ "command": command }),
                    });
                }
                Some("mcp_tool_call") => {
                    let name = format!(
                        "{}.{}",
                        str_of(item, "server").unwrap_or("mcp"),
                        str_of(item, "tool").unwrap_or("tool")
                    );
                    out.push(AgentEvent::ToolStart {
                        id: item_id(),
                        name: name.clone(),
                        verb: ToolVerb::Other,
                        target: name,
                        input: item.get("arguments").cloned().unwrap_or(Value::Null),
                    });
                }
                Some("web_search") => out.push(AgentEvent::ToolStart {
                    id: item_id(),
                    name: "web_search".into(),
                    verb: ToolVerb::Search,
                    target: one_line(str_of(item, "query").unwrap_or_default()),
                    input: Value::Null,
                }),
                _ => {}
            },
            Some("item.completed") => match str_of(item, "type") {
                Some("agent_message") => {
                    let text = str_of(item, "text").unwrap_or_default();
                    if !text.trim().is_empty() {
                        self.last_text = text.into();
                        out.push(AgentEvent::Text { text: text.into() });
                    }
                }
                Some("reasoning") => {
                    if let Some(t) = str_of(item, "text").filter(|t| !t.trim().is_empty()) {
                        out.push(AgentEvent::Thinking { text: t.into() });
                    }
                }
                Some("command_execution") => out.push(AgentEvent::ToolEnd {
                    id: item_id(),
                    output: str_of(item, "aggregated_output").unwrap_or_default().into(),
                    error: str_of(item, "status") == Some("failed")
                        || item
                            .get("exit_code")
                            .and_then(Value::as_i64)
                            .is_some_and(|c| c != 0),
                }),
                Some("file_change") => {
                    let changes = item["changes"].as_array().cloned().unwrap_or_default();
                    let path =
                        |c: &Value| rel_path(str_of(c, "path").unwrap_or_default(), &self.cwd);
                    let files: Vec<String> = changes.iter().map(path).collect();
                    out.push(AgentEvent::ToolStart {
                        id: item_id(),
                        name: "apply_patch".into(),
                        verb: ToolVerb::Edit,
                        target: files.join(", "),
                        input: Value::Null,
                    });
                    out.push(AgentEvent::ToolEnd {
                        id: item_id(),
                        output: changes
                            .iter()
                            .map(|c| format!("{} {}", str_of(c, "kind").unwrap_or("edit"), path(c)))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        error: str_of(item, "status") == Some("failed"),
                    });
                }
                Some("mcp_tool_call") => out.push(AgentEvent::ToolEnd {
                    id: item_id(),
                    output: match item.get("error").filter(|e| !e.is_null()) {
                        Some(e) => content_text(e),
                        None => content_text(&item["result"]["content"]),
                    },
                    error: item.get("error").is_some_and(|e| !e.is_null()),
                }),
                Some("web_search") => out.push(AgentEvent::ToolEnd {
                    id: item_id(),
                    output: String::new(),
                    error: false,
                }),
                Some("error") => out.push(AgentEvent::Log {
                    text: str_of(item, "message").unwrap_or("error").into(),
                }),
                _ => {}
            },
            Some("turn.completed") => {
                let u = &d["usage"];
                self.usage.tokens_in += u64_of(u, "input_tokens");
                self.usage.tokens_out += u64_of(u, "output_tokens");
                out.push(AgentEvent::Usage(self.usage));
            }
            Some("turn.failed") => {
                self.error = Some(
                    str_of(&d["error"], "message")
                        .unwrap_or("turn failed")
                        .into(),
                );
            }
            Some("error") => out.push(AgentEvent::Log {
                text: str_of(&d, "message").map_or_else(|| d.to_string(), Into::into),
            }),
            _ => {}
        }
        out
    }

    fn finish(&mut self, exit_code: Option<i32>, stderr: &str) -> RunOutcome {
        RunOutcome {
            text: self.last_text.clone(),
            error: self
                .error
                .take()
                .or_else(|| exit_error("codex", exit_code, stderr)),
            stopped: false,
            usage: self.usage,
        }
    }
}

#[derive(Default)]
struct AntigravityParser {
    cwd: PathBuf,
    /// Tool steps already announced: a long tool may report `ACTIVE` more than once.
    tools_started: HashSet<u64>,
    /// Text of the agent response being streamed, by step index.
    streaming: HashMap<u64, String>,
    last_text: String,
    usage: Usage,
    result: Option<RunOutcome>,
    denied_actions: Vec<String>,
}

impl StreamParser for AntigravityParser {
    fn line(&mut self, line: &str) -> Vec<AgentEvent> {
        let Some(d) = parse_json(line) else {
            return non_json(line);
        };
        let mut out = Vec::new();
        match str_of(&d, "event") {
            Some("init") => {
                if let Some(id) = str_of(&d, "conversation_id") {
                    out.push(AgentEvent::Session { id: id.into() });
                }
            }
            Some("step_update") => {
                let s = &d["step_update"];
                let idx = u64_of(s, "step_index");
                let state = str_of(s, "state").unwrap_or_default();
                match str_of(s, "step_type") {
                    Some("agent_response") => {
                        if let Some(t) = str_of(s, "thinking_delta").filter(|t| !t.is_empty()) {
                            out.push(AgentEvent::Thinking { text: t.into() });
                        }
                        if let Some(t) = str_of(s, "text_delta").filter(|t| !t.is_empty()) {
                            self.streaming.entry(idx).or_default().push_str(t);
                            out.push(AgentEvent::TextDelta { text: t.into() });
                        }
                        if state == "DONE" {
                            let text = self.streaming.remove(&idx).unwrap_or_default();
                            let text = text.trim();
                            if !text.is_empty() {
                                self.last_text = text.into();
                                out.push(AgentEvent::Text { text: text.into() });
                            }
                        }
                    }
                    Some("tool") => {
                        let info = &s["tool_info"];
                        let name = str_of(info, "name")
                            .or(str_of(s, "tool_name"))
                            .unwrap_or("tool");
                        let id = format!("step-{idx}");
                        match state {
                            "ACTIVE" if self.tools_started.insert(idx) => {
                                let input = info.get("parameters").cloned().unwrap_or(Value::Null);
                                let (verb, target) = describe_tool(name, &input, &self.cwd);
                                out.push(AgentEvent::ToolStart {
                                    id,
                                    name: name.into(),
                                    verb,
                                    target,
                                    input,
                                });
                            }
                            "DONE" | "ERROR" | "FAILED" => {
                                self.tools_started.remove(&idx);
                                let output = info
                                    .get("output")
                                    .filter(|o| !o.is_null())
                                    .or(info.get("error"))
                                    .map(content_text)
                                    .unwrap_or_default();
                                out.push(AgentEvent::ToolEnd {
                                    id,
                                    output,
                                    error: state != "DONE",
                                });
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
                if let Some(u) = s.get("usage") {
                    self.usage.tokens_in +=
                        u64_of(u, "input_tokens") + u64_of(u, "cache_read_tokens");
                    self.usage.tokens_out += u64_of(u, "output_tokens");
                    out.push(AgentEvent::Usage(self.usage));
                }
            }
            Some("result") => {
                let r = &d["result"];
                let status = str_of(r, "status").unwrap_or("SUCCESS");
                self.denied_actions = r["denied_actions"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| str_of(x, "action").or(str_of(x, "display_name")))
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if !self.denied_actions.is_empty() {
                    out.push(AgentEvent::Log {
                        text: format!(
                            "Antigravity refused in headless mode: {}",
                            self.denied_actions.join(", ")
                        ),
                    });
                }
                let error = (status != "SUCCESS").then(|| {
                    r.get("error")
                        .filter(|e| !e.is_null())
                        .map_or_else(|| status.to_string(), content_text)
                });
                self.result = Some(RunOutcome {
                    text: str_of(r, "response").map_or_else(|| self.last_text.clone(), Into::into),
                    error,
                    stopped: false,
                    usage: self.usage,
                });
            }
            Some("error") => out.push(AgentEvent::Log {
                text: d
                    .get("error")
                    .or(d.get("message"))
                    .map_or_else(|| d.to_string(), content_text),
            }),
            _ => {}
        }
        out
    }

    fn finish(&mut self, exit_code: Option<i32>, stderr: &str) -> RunOutcome {
        let mut outcome = self.result.take().unwrap_or_else(|| RunOutcome {
            text: self.last_text.clone(),
            error: exit_error("agy", exit_code, stderr)
                .or_else(|| Some("agy ended without a result".into())),
            stopped: false,
            usage: self.usage,
        });
        // A refused permission is a failure even though agy exits with 0 and reports success
        // with an empty answer.
        if outcome.error.is_none() && outcome.text.trim().is_empty() {
            if let Some(denied) = headless_denial(stderr, &self.denied_actions) {
                outcome.error = Some(denied);
            }
        }
        outcome
    }
}

/// A headless agy run that needs a permission it cannot ask for is refused and explains that
/// only on stderr (`… required the "write_file" permission that headless mode cannot prompt
/// for, so it was auto-denied`), often after `--mode auto is not available …`.
fn headless_denial(stderr: &str, denied_actions: &[String]) -> Option<String> {
    let line = stderr
        .lines()
        .find(|l| l.contains("auto-denied") || l.contains("cannot prompt for"));
    if line.is_none() && denied_actions.is_empty() {
        return None;
    }
    let permission = line
        .and_then(|l| l.split("required the \"").nth(1))
        .and_then(|rest| rest.split('"').next())
        .or(denied_actions.first().map(String::as_str))
        .unwrap_or("tool");
    let mut msg = format!(
        "Antigravity refused the \"{permission}\" permission: a headless run cannot ask for \
         approval, so the agent stopped without finishing."
    );
    if let Some(reason) = stderr.lines().find_map(|l| {
        l.split_once("--mode auto is not available ")
            .map(|(_, r)| r)
    }) {
        let reason = reason.split(';').next().unwrap_or(reason).trim();
        msg.push_str(&format!(
            " agy could not use --mode auto ({reason}) and ran in the mode that asks first."
        ));
    }
    msg.push_str(" Choose Full access, or allow the tool in Antigravity's settings, then retry.");
    Some(msg)
}

#[derive(Default)]
struct OpenCodeParser {
    cwd: PathBuf,
    /// Tool calls already announced: a call may be reported again as it runs.
    tools_started: HashSet<String>,
    session_sent: bool,
    message_id: String,
    message_text: String,
    error: Option<String>,
    usage: Usage,
}

impl StreamParser for OpenCodeParser {
    fn line(&mut self, line: &str) -> Vec<AgentEvent> {
        let Some(d) = parse_json(line) else {
            return non_json(line);
        };
        let mut out = Vec::new();
        if !self.session_sent {
            if let Some(id) = str_of(&d, "sessionID") {
                self.session_sent = true;
                out.push(AgentEvent::Session { id: id.into() });
            }
        }
        let p = &d["part"];
        match str_of(&d, "type") {
            Some("text") => {
                if let Some(text) = str_of(p, "text").filter(|t| !t.trim().is_empty()) {
                    let msg = str_of(p, "messageID").unwrap_or_default();
                    if msg != self.message_id {
                        self.message_id = msg.into();
                        self.message_text.clear();
                    }
                    if !self.message_text.is_empty() {
                        self.message_text.push('\n');
                    }
                    self.message_text.push_str(text);
                    out.push(AgentEvent::Text { text: text.into() });
                }
            }
            Some("reasoning") => {
                if let Some(t) = str_of(p, "text").filter(|t| !t.trim().is_empty()) {
                    out.push(AgentEvent::Thinking { text: t.into() });
                }
            }
            Some("tool_use") => {
                let st = &p["state"];
                let name = str_of(p, "tool").unwrap_or("tool");
                let id = str_of(p, "callID")
                    .or(str_of(p, "id"))
                    .unwrap_or_default()
                    .to_string();
                if self.tools_started.insert(id.clone()) {
                    let input = st.get("input").cloned().unwrap_or(Value::Null);
                    let (verb, target) = describe_tool(name, &input, &self.cwd);
                    out.push(AgentEvent::ToolStart {
                        id: id.clone(),
                        name: name.into(),
                        verb,
                        target,
                        input,
                    });
                }
                let status = str_of(st, "status");
                if matches!(status, Some("completed" | "error")) {
                    self.tools_started.remove(&id);
                    let output = st
                        .get("output")
                        .filter(|o| !o.is_null())
                        .or(st.get("error"))
                        .map(content_text)
                        .unwrap_or_default();
                    out.push(AgentEvent::ToolEnd {
                        id,
                        output,
                        error: status == Some("error"),
                    });
                }
            }
            Some("step_finish") => {
                let t = &p["tokens"];
                self.usage.tokens_in +=
                    u64_of(t, "input") + u64_of(&t["cache"], "read") + u64_of(&t["cache"], "write");
                self.usage.tokens_out += u64_of(t, "output");
                if let Some(cost) = p.get("cost").and_then(Value::as_f64) {
                    *self.usage.cost_usd.get_or_insert(0.0) += cost;
                }
                out.push(AgentEvent::Usage(self.usage));
            }
            Some("retry") => out.push(AgentEvent::Log {
                text: format!(
                    "retrying ({}): {}",
                    u64_of(&d, "attempt"),
                    opencode_error(&d["error"])
                ),
            }),
            Some("error") => {
                let msg = opencode_error(&d["error"]);
                out.push(AgentEvent::Log { text: msg.clone() });
                self.error = Some(msg);
            }
            _ => {}
        }
        out
    }

    fn finish(&mut self, exit_code: Option<i32>, stderr: &str) -> RunOutcome {
        RunOutcome {
            text: self.message_text.clone(),
            error: self
                .error
                .take()
                .or_else(|| exit_error("opencode", exit_code, stderr)),
            stopped: false,
            usage: self.usage,
        }
    }
}

fn opencode_error(e: &Value) -> String {
    str_of(&e["data"], "message")
        .or(str_of(e, "message"))
        .map_or_else(|| content_text(e), str::to_string)
}

/// First value among `keys` in a tool input, matching keys without case, `_` and `-`.
fn pick(input: &Value, keys: &[&str]) -> Option<String> {
    let obj = input.as_object()?;
    let norm = |k: &str| k.to_ascii_lowercase().replace(['_', '-'], "");
    keys.iter().find_map(|key| {
        let key = norm(key);
        obj.iter()
            .find(|(k, _)| norm(k) == key)
            .and_then(|(_, v)| match v {
                Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
                Value::Array(a) => a.first().and_then(Value::as_str).map(|_| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                }),
                _ => None,
            })
    })
}

/// Collapses whitespace and cuts `s` to 160 characters.
fn one_line(s: &str) -> String {
    const MAX: usize = 160;
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > MAX {
        let mut cut: String = t.chars().take(MAX - 1).collect();
        cut.push('…');
        cut
    } else {
        t
    }
}

/// `path` relative to `cwd` when it lies inside it, also for a path without a drive letter on
/// Windows (as CLIs running in WSL or Git Bash print them).
fn rel_path(path: &str, cwd: &Path) -> String {
    let p = Path::new(path);
    // `has_root`, not `is_absolute`: true for `/work/a.txt` on Windows too.
    if p.has_root() && !cwd.as_os_str().is_empty() {
        if let Ok(rel) = p.strip_prefix(cwd) {
            let s = rel.to_string_lossy();
            return if s.is_empty() { ".".into() } else { s.into() };
        }
    }
    path.into()
}

/// Strips the `/bin/bash -lc '…'` wrapper some CLIs put around commands.
fn clean_command(cmd: &str) -> String {
    let t = cmd.trim();
    for shell in [
        "/bin/bash",
        "/usr/bin/bash",
        "/bin/zsh",
        "/usr/bin/zsh",
        "/bin/sh",
    ] {
        for flag in [" -lc ", " -c "] {
            if let Some(rest) = t.strip_prefix(shell).and_then(|r| r.strip_prefix(flag)) {
                let rest = rest.trim();
                for q in ['\'', '"'] {
                    if rest.len() >= 2 && rest.starts_with(q) && rest.ends_with(q) {
                        return rest[1..rest.len() - 1].to_string();
                    }
                }
                return rest.to_string();
            }
        }
    }
    t.to_string()
}

/// Classifies a tool call by its name and input, across the CLIs' different tool names.
pub fn describe_tool(name: &str, input: &Value, cwd: &Path) -> (ToolVerb, String) {
    let n = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    let cmd = pick(input, &["command", "commandLine", "cmd", "script"]);
    let file = pick(
        input,
        &[
            "file_path",
            "absolutePath",
            "targetFile",
            "path",
            "file",
            "notebook_path",
            "directoryPath",
            "dirPath",
            "searchPath",
            "uri",
        ],
    );
    let pattern = pick(
        input,
        &[
            "pattern",
            "query",
            "regex",
            "search",
            "glob",
            "searchPattern",
            "q",
        ],
    );
    let url = pick(input, &["url", "href"]);
    let desc = pick(input, &["description", "prompt", "task"]);
    let file_rel = || rel_path(file.as_deref().unwrap_or_default(), cwd);

    if has(&["bash", "shell", "exec", "command", "terminal", "powershell"])
        || (cmd.is_some() && !has(&["read", "view"]))
    {
        return (
            ToolVerb::Run,
            one_line(&clean_command(cmd.as_deref().unwrap_or(name))),
        );
    }
    if has(&["todo", "plan"]) {
        return (ToolVerb::Plan, String::new());
    }
    if ["task", "agent", "delegate"]
        .iter()
        .any(|p| n.starts_with(p))
        || has(&["subagent"])
    {
        return (
            ToolVerb::Delegate,
            one_line(desc.as_deref().unwrap_or_default()),
        );
    }
    if has(&["browser"]) {
        let target = url.or(pattern).unwrap_or_default();
        return (ToolVerb::Browse, one_line(&target));
    }
    if has(&["websearch", "web_search", "search_web"]) {
        return (
            ToolVerb::Search,
            one_line(pattern.as_deref().unwrap_or_default()),
        );
    }
    if has(&["fetch", "url", "http"]) {
        return (
            ToolVerb::Fetch,
            one_line(url.as_deref().unwrap_or_default()),
        );
    }
    if has(&["grep", "search", "find", "glob", "codebase"]) {
        let target = pattern.map_or_else(file_rel, |p| one_line(&p));
        return (ToolVerb::Search, target);
    }
    if n == "ls" || has(&["list", "_dir"]) || n.ends_with("dir") {
        let target = if file.is_some() {
            file_rel()
        } else {
            ".".into()
        };
        return (ToolVerb::List, target);
    }
    if has(&["edit", "replace", "patch", "apply", "multi", "update"]) {
        return (ToolVerb::Edit, file_rel());
    }
    if has(&["write", "create", "save", "new_file"]) {
        return (ToolVerb::Write, file_rel());
    }
    if has(&["read", "view", "cat", "open", "get_file"]) {
        return (ToolVerb::Read, file_rel());
    }
    match file {
        Some(_) => (ToolVerb::Other, format!("{name} {}", file_rel())),
        None => (ToolVerb::Other, name.to_string()),
    }
}

/// Bytes of stderr kept for [`StreamParser::finish`].
const STDERR_TAIL_BYTES: usize = 16 * 1024;

/// The CLI's process; `None` once it has exited and been reaped, when its id may already
/// name another process and nothing must signal it.
type SharedChild = Arc<Mutex<Option<Child>>>;

/// A running agent. Dropping it does not stop the process; call [`AgentRun::stop`].
pub struct AgentRun {
    child: SharedChild,
    stop_requested: AtomicBool,
    /// Set once the process was actually terminated, read when the run ends.
    stopped: Arc<AtomicBool>,
}

impl AgentRun {
    /// Stops the agent and every process it started. The run still ends with
    /// [`AgentEvent::Finished`], marked `stopped` unless it had ended already. Returns at
    /// once; the processes get two seconds to exit before they are killed.
    pub fn stop(&self) {
        if self.stop_requested.swap(true, Ordering::SeqCst) {
            return;
        }
        let child = Arc::clone(&self.child);
        let stopped = Arc::clone(&self.stopped);
        thread::spawn(move || terminate(&child, &stopped, Duration::from_secs(2)));
    }

    /// Kills the agent and every process it started at once, without a grace period, and
    /// waits for that: for when GLCode exits. If a [`stop`](Self::stop) is already waiting
    /// for the processes to exit, this waits for it (two seconds at most).
    pub fn terminate(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        terminate(&self.child, &self.stopped, Duration::ZERO);
    }
}

fn terminate(child: &Mutex<Option<Child>>, stopped: &AtomicBool, grace: Duration) {
    if let Ok(mut guard) = child.lock() {
        // Taken out: `terminate_tree` reaps the child, so its id must not be signalled again.
        if let Some(mut c) = guard.take() {
            // Set under the lock: the run's thread reads it after it found the child gone.
            stopped.store(true, Ordering::SeqCst);
            glcode_common::process::terminate_tree(&mut c, grace);
        }
    }
}

/// Starts `spec` with the CLI at `program`. Events arrive on the receiver until
/// [`AgentEvent::Finished`]; the channel closes after it.
pub fn start(
    spec: &RunSpec,
    program: &Path,
) -> std::io::Result<(AgentRun, mpsc::Receiver<AgentEvent>)> {
    spawn_run(
        program,
        &invocation(spec),
        &spec.cwd,
        parser(spec.harness, &spec.cwd),
    )
}

fn spawn_run(
    program: &Path,
    inv: &Invocation,
    cwd: &Path,
    parser: Box<dyn StreamParser>,
) -> std::io::Result<(AgentRun, mpsc::Receiver<AgentEvent>)> {
    let mut cmd = Command::new(program);
    cmd.args(&inv.args)
        .current_dir(cwd)
        .env("NO_COLOR", "1")
        .stdin(if inv.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &inv.env {
        cmd.env(k, v);
    }
    let mut child = glcode_common::process::spawn_in_new_group(&mut cmd).spawn()?;

    if let (Some(text), Some(mut stdin)) = (inv.stdin.clone(), child.stdin.take()) {
        // A separate thread: a large prompt fills the pipe before the CLI starts reading it.
        thread::spawn(move || {
            let _ = stdin.write_all(text.as_bytes());
        });
    }
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let child: SharedChild = Arc::new(Mutex::new(Some(child)));
    let stopped = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let run = AgentRun {
        child: Arc::clone(&child),
        stop_requested: AtomicBool::new(false),
        stopped: Arc::clone(&stopped),
    };

    // The parser and the only sender, shared by the stdout reader and the thread that ends
    // the run. That thread takes them out to send `Finished`, so nothing can follow it and the
    // channel closes even while a leftover process keeps stdout open.
    let stream = Arc::new(Mutex::new(Some((parser, tx))));
    let (stdout_done_tx, stdout_done) = mpsc::channel::<()>();
    {
        let stream = Arc::clone(&stream);
        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let Ok(mut guard) = stream.lock() else { break };
                        let Some((parser, tx)) = guard.as_mut() else {
                            // The run has ended: drain the pipe, so whoever still writes to
                            // it never blocks on a full pipe.
                            drop(guard);
                            drop(buf);
                            let _ = std::io::copy(&mut reader, &mut std::io::sink());
                            return;
                        };
                        for event in parser.line(&String::from_utf8_lossy(&buf)) {
                            // The receiver may be gone (window closed): keep draining.
                            let _ = tx.send(event);
                        }
                    }
                }
            }
            let _ = stdout_done_tx.send(());
        });
    }
    // Kept as bytes and decoded once: a character may be split between two reads.
    let stderr_tail = Arc::new(Mutex::new(Vec::new()));
    let (stderr_done_tx, stderr_done) = mpsc::channel::<()>();
    {
        let tail = Arc::clone(&stderr_tail);
        thread::spawn(move || {
            let mut stderr = stderr;
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let Ok(mut tail) = tail.lock() else { break };
                        tail.extend_from_slice(&buf[..n]);
                        if tail.len() > STDERR_TAIL_BYTES {
                            let excess = tail.len() - STDERR_TAIL_BYTES;
                            tail.drain(..excess);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = stderr_done_tx.send(());
        });
    }

    thread::spawn(move || {
        // Ends when the output is read to its end, or `PIPE_LINGER` after the CLI exited: a
        // process it left behind (a dev server started with `&`) may keep the pipes open.
        let (code, output_done) = wait_for_output_or_exit(&child, &stdout_done);
        // stderr closes with stdout, unless the leftover process holds it too.
        let _ = stderr_done.recv_timeout(if output_done {
            PIPE_LINGER
        } else {
            Duration::from_millis(100)
        });
        let stderr = stderr_tail
            .lock()
            .map(|t| String::from_utf8_lossy(&t).into_owned())
            .unwrap_or_default();
        let Some((mut parser, tx)) = stream.lock().ok().and_then(|mut s| s.take()) else {
            return;
        };
        let mut outcome = parser.finish(code, &stderr);
        if stopped.load(Ordering::SeqCst) {
            outcome.stopped = true;
            outcome.error = None;
        }
        let _ = tx.send(AgentEvent::Finished(outcome));
    });
    Ok((run, rx))
}

/// How long the pipes may stay open after the CLI exited before the run ends without them.
const PIPE_LINGER: Duration = Duration::from_secs(2);

/// Waits until the CLI has exited and `stdout_done` reports the end of its output, or for
/// [`PIPE_LINGER`] after the exit when the output does not end; returns the exit code and
/// whether the output ended. The lock is held only briefly, so [`AgentRun::stop`] can still
/// reach the process; the reaped child is taken out. The code is unknown when a stop took the
/// child first.
fn wait_for_output_or_exit(
    child: &Mutex<Option<Child>>,
    stdout_done: &mpsc::Receiver<()>,
) -> (Option<i32>, bool) {
    // `Ok` or `Disconnected`: the reader has finished.
    let ended = |r: Result<(), mpsc::RecvTimeoutError>| r != Err(mpsc::RecvTimeoutError::Timeout);
    let mut output_done = false;
    loop {
        let Ok(mut guard) = child.lock() else {
            return (None, output_done);
        };
        let exited = match guard.as_mut().map(Child::try_wait) {
            Some(Ok(None)) => None,
            Some(Ok(Some(status))) => Some(status.code()),
            Some(Err(_)) | None => Some(None),
        };
        if let Some(code) = exited {
            *guard = None;
            drop(guard);
            if !output_done {
                output_done = ended(stdout_done.recv_timeout(PIPE_LINGER));
            }
            return (code, output_done);
        }
        drop(guard);
        if output_done {
            thread::sleep(Duration::from_millis(20));
        } else {
            output_done = ended(stdout_done.recv_timeout(Duration::from_millis(20)));
        }
    }
}

/// Directories the CLIs' installers use besides `PATH`, for an IDE started from a desktop
/// launcher whose `PATH` lacks the user's shell additions.
pub fn harness_search_dirs() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    [
        ".local/bin",
        ".opencode/bin",
        ".claude/local",
        ".npm-global/bin",
        "bin",
    ]
    .iter()
    .map(|d| home.join(d))
    .collect()
}

/// Full path of `harness`'s CLI, if installed.
pub fn find_harness(harness: HarnessKind) -> Option<PathBuf> {
    glcode_common::find_executable(harness.binary_name(), &harness_search_dirs())
}

/// Model ids to offer for `harness`: Claude Code's aliases, the models in Codex's cache, or
/// what `agy models` and `opencode models` print. Runs the CLI (`program`), which may take a
/// few seconds: call it off the UI thread. Empty when nothing is known.
pub fn list_models(harness: HarnessKind, program: Option<&Path>) -> Vec<String> {
    let run = |args: &[&str]| -> String {
        program
            .and_then(|p| output_within(p, args, MODEL_LIST_TIMEOUT))
            .unwrap_or_default()
    };
    match harness {
        HarnessKind::ClaudeCode => ["opus", "sonnet", "haiku", "fable"]
            .map(String::from)
            .to_vec(),
        HarnessKind::CodexCli => dirs::home_dir()
            .and_then(|h| std::fs::read(h.join(".codex/models_cache.json")).ok())
            .map(|json| codex_models(&json))
            .unwrap_or_default(),
        HarnessKind::AntigravityCli => agy_models(&run(&["models"])),
        HarnessKind::OpenCode => opencode_models(&run(&["models"])),
    }
}

/// How long a CLI may take to list its models.
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(20);

/// Standard output of `program args` if it succeeds within `limit`; it is killed (with
/// whatever it started) otherwise.
fn output_within(program: &Path, args: &[&str], limit: Duration) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = glcode_common::process::spawn_in_new_group(&mut cmd)
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let deadline = std::time::Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if std::time::Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(50));
            }
            _ => break None,
        }
    };
    // Also ends what it left running, which would keep the pipe open.
    glcode_common::process::terminate_tree(&mut child, Duration::ZERO);
    let out = reader.join().ok()?;
    status
        .filter(|s| s.success())
        .map(|_| String::from_utf8_lossy(&out).into_owned())
}

/// Listed models of Codex's `models_cache.json` (`{"models": [{"slug", "visibility"}]}`).
fn codex_models(json: &[u8]) -> Vec<String> {
    let Ok(v) = serde_json::from_slice::<Value>(json) else {
        return Vec::new();
    };
    v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| str_of(m, "visibility") != Some("hide"))
        .filter_map(|m| str_of(m, "slug"))
        .map(str::to_string)
        .collect()
}

/// `agy models` prints `id<TAB>name` lines after a progress line.
fn agy_models(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.split_once('\t').map(|(id, _)| id.trim()))
        .filter(|id| !id.is_empty() && !id.contains(' '))
        .map(str::to_string)
        .collect()
}

/// `opencode models` prints one `provider/model` per line.
fn opencode_models(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|l| l.contains('/') && !l.contains(char::is_whitespace))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_lines(harness: HarnessKind, lines: &[&str]) -> Vec<AgentEvent> {
        let mut p = parser(harness, Path::new("/work/proj"));
        lines.iter().flat_map(|l| p.line(l)).collect()
    }

    fn finish(
        harness: HarnessKind,
        lines: &[&str],
        code: Option<i32>,
        stderr: &str,
    ) -> (Vec<AgentEvent>, RunOutcome) {
        let mut p = parser(harness, Path::new("/work/proj"));
        let events = lines.iter().flat_map(|l| p.line(l)).collect();
        (events, p.finish(code, stderr))
    }

    fn spec(harness: HarnessKind) -> RunSpec {
        RunSpec::new(harness, "fix it", "/work/proj")
    }

    #[test]
    fn claude_invocation_maps_model_effort_access_and_resume() {
        let mut s = spec(HarnessKind::ClaudeCode);
        s.model = Some("opus".into());
        s.effort = Some(Effort::High);
        s.resume = Some("abc".into());
        s.access = Access::ReadOnly;
        let inv = invocation(&s);
        let a = inv.args.join(" ");
        assert!(
            a.starts_with("-p --output-format stream-json --verbose --include-partial-messages")
        );
        assert!(a.contains("--model opus --effort high --resume abc"));
        assert!(a.contains("--permission-mode dontAsk --allowedTools Read Glob"));
        for risky in ["Bash(rm", "Bash(find", "Bash(rg", "Bash(git diff"] {
            assert!(!a.contains(risky), "read-only must not allow {risky}");
        }
        assert_eq!(inv.stdin.as_deref(), Some("fix it"));

        s.access = Access::Full;
        assert!(invocation(&s)
            .args
            .join(" ")
            .contains("--permission-mode bypassPermissions"));
        s.access = Access::Edits;
        assert!(invocation(&s)
            .args
            .join(" ")
            .contains("--permission-mode auto"));
    }

    #[test]
    fn codex_invocation_resumes_and_reads_prompt_from_stdin() {
        let mut s = spec(HarnessKind::CodexCli);
        s.effort = Some(Effort::Max);
        s.access = Access::ReadOnly;
        s.add_dirs = vec![PathBuf::from("/extra")];
        let a = invocation(&s).args;
        assert_eq!(&a[..3], ["exec", "--json", "--skip-git-repo-check"]);
        let joined = a.join(" ");
        assert!(
            joined.contains("--effort xhigh"),
            "codex has no `max`: {joined}"
        );
        assert!(joined.contains("sandbox_mode=\"read-only\" -c approval_policy=\"never\""));
        assert!(joined.contains("--add-dir /extra"));
        assert_eq!(a.last().map(String::as_str), Some("-"));

        s.resume = Some("t1".into());
        s.access = Access::Edits;
        let a = invocation(&s).args;
        assert_eq!(&a[..3], ["exec", "resume", "t1"]);
        let joined = a.join(" ");
        assert!(joined.contains("sandbox_mode=\"workspace-write\""));
        assert!(
            !joined.contains("--add-dir"),
            "`exec resume` has no --add-dir"
        );
    }

    #[test]
    fn antigravity_invocation_skips_effort_named_by_the_model() {
        let mut s = spec(HarnessKind::AntigravityCli);
        s.effort = Some(Effort::Low);
        s.resume = Some("c1".into());
        let a = invocation(&s).args.join(" ");
        assert!(a.contains("--effort low --conversation c1 --mode auto"));
        assert!(a.ends_with("-p=fix it"));

        s.model = Some("gemini-3-flash-medium".into());
        s.access = Access::ReadOnly;
        s.prompt = "-x".into();
        let a = invocation(&s).args;
        assert!(!a.contains(&"--effort".to_string()));
        assert!(a.join(" ").contains("--mode plan"));
        assert_eq!(a.last().map(String::as_str), Some("-p=-x"));
        assert_eq!(invocation(&s).stdin, None);
    }

    #[test]
    fn opencode_invocation_puts_effort_in_the_model_variant() {
        let mut s = spec(HarnessKind::OpenCode);
        s.effort = Some(Effort::High);
        assert!(
            !invocation(&s).args.contains(&"-m".to_string()),
            "no model, no variant"
        );
        s.model = Some("anthropic/claude-sonnet".into());
        s.resume = Some("ses_1".into());
        s.access = Access::ReadOnly;
        s.prompt = "--help me".into();
        let inv = invocation(&s);
        let a = inv.args.join(" ");
        assert!(a.contains("-m anthropic/claude-sonnet#high -s ses_1 --auto -- --help me"));
        assert!(inv
            .env
            .iter()
            .any(|(k, v)| k == "OPENCODE_CONFIG_CONTENT" && v.contains("\"edit\":\"deny\"")));
        s.access = Access::Edits;
        assert!(invocation(&s).env.is_empty());
    }

    // Lines below are trimmed copies of real output (Claude Code 2.1, Codex CLI 0.180,
    // Antigravity CLI 1.6, OpenCode 2.6).

    #[test]
    fn parses_claude_stream() {
        let lines = [
            r#"{"type":"system","subtype":"init","cwd":"/work/proj","session_id":"s-1","tools":["Read"]}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me read"}},"parent_tool_use_id":null}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"/work/proj/a.txt"}}]},"parent_tool_use_id":null}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t1","type":"tool_result","content":"1\thello\n"}]},"parent_tool_use_id":null}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"It says"}},"parent_tool_use_id":null}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x"}},"parent_tool_use_id":"t9"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"It says hello."}]},"parent_tool_use_id":null}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"sub-agent text"}]},"parent_tool_use_id":"t9"}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"It says hello.","session_id":"s-1","total_cost_usd":0.005,"usage":{"input_tokens":4,"cache_creation_input_tokens":100,"cache_read_input_tokens":50,"output_tokens":98}}"#,
        ];
        let (events, outcome) = finish(HarnessKind::ClaudeCode, &lines, Some(0), "");
        assert_eq!(events[0], AgentEvent::Session { id: "s-1".into() });
        assert_eq!(
            events[1],
            AgentEvent::Thinking {
                text: "Let me read".into()
            }
        );
        assert!(
            matches!(&events[2], AgentEvent::ToolStart { verb: ToolVerb::Read, target, .. } if target == "a.txt")
        );
        assert!(
            matches!(&events[3], AgentEvent::ToolEnd { id, output, error: false } if id == "t1" && output.contains("hello"))
        );
        assert_eq!(
            events[4],
            AgentEvent::TextDelta {
                text: "It says".into()
            }
        );
        assert_eq!(
            events[5],
            AgentEvent::Text {
                text: "It says hello.".into()
            }
        );
        assert!(matches!(events[6], AgentEvent::Usage(_)));
        assert_eq!(events.len(), 7, "sub-agent text stays out: {events:?}");
        assert_eq!(outcome.text, "It says hello.");
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.usage.tokens_in, 154);
        assert_eq!(outcome.usage.tokens_out, 98);
        assert_eq!(outcome.usage.cost_usd, Some(0.005));
    }

    #[test]
    fn claude_api_error_is_reported_once() {
        let lines = [
            r#"{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"There's an issue with the selected model (x)."}]},"parent_tool_use_id":null,"error":"model_not_found"}"#,
            r#"{"type":"result","subtype":"success","is_error":true,"result":"There's an issue with the selected model (x).","usage":{}}"#,
        ];
        let (events, outcome) = finish(HarnessKind::ClaudeCode, &lines, Some(1), "");
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Text { .. })),
            "{events:?}"
        );
        assert_eq!(
            outcome.error.as_deref(),
            Some("There's an issue with the selected model (x).")
        );
    }

    #[test]
    fn claude_failure_without_result_reports_stderr() {
        let (_, outcome) = finish(
            HarnessKind::ClaudeCode,
            &[],
            Some(1),
            "Error: Invalid API key\n",
        );
        assert_eq!(
            outcome.error.as_deref(),
            Some("claude exited with code 1: Error: Invalid API key")
        );
        let said = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"I'll inspect foo.rs."}]},"parent_tool_use_id":null}"#;
        let err = r#"{"type":"result","subtype":"error_max_turns","is_error":true,"usage":{}}"#;
        let (_, outcome) = finish(HarnessKind::ClaudeCode, &[said, err], Some(0), "");
        assert_eq!(outcome.error.as_deref(), Some("error_max_turns"));
        assert_eq!(outcome.text, "I'll inspect foo.rs.");
        let err = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["API Error: 529 overloaded"],"usage":{}}"#;
        let (_, outcome) = finish(HarnessKind::ClaudeCode, &[said, err], Some(1), "");
        assert_eq!(outcome.error.as_deref(), Some("API Error: 529 overloaded"));
    }

    #[test]
    fn parses_codex_stream() {
        let lines = [
            r#"{"type":"thread.started","thread_id":"th-1"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"I'll read a.txt now.","phase":"commentary"}}"#,
            r#"{"type":"item.started","item":{"id":"item_1","type":"tool_call","tool":"exec"}}"#,
            r#"{"type":"item.started","item":{"id":"item_2","type":"command_execution","command":"/bin/bash -lc 'cat a.txt'","aggregated_output":"","exit_code":null,"status":"in_progress"}}"#,
            r#"{"type":"item.completed","item":{"id":"item_2","type":"command_execution","command":"/bin/bash -lc 'cat a.txt'","aggregated_output":"hello\n","exit_code":0,"status":"completed"}}"#,
            r#"{"type":"item.completed","item":{"id":"item_4","type":"file_change","changes":[{"path":"/work/proj/src/a.rs","kind":"update"}],"status":"completed"}}"#,
            r#"{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"The file says hello.","phase":"final_answer"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":27983,"cached_input_tokens":23299,"output_tokens":52}}"#,
        ];
        let (events, outcome) = finish(HarnessKind::CodexCli, &lines, Some(0), "");
        assert_eq!(events[0], AgentEvent::Session { id: "th-1".into() });
        assert_eq!(
            events[1],
            AgentEvent::Text {
                text: "I'll read a.txt now.".into()
            }
        );
        assert!(
            matches!(&events[2], AgentEvent::ToolStart { verb: ToolVerb::Run, target, .. } if target == "cat a.txt")
        );
        assert!(
            matches!(&events[3], AgentEvent::ToolEnd { output, error: false, .. } if output == "hello\n")
        );
        assert!(
            matches!(&events[4], AgentEvent::ToolStart { verb: ToolVerb::Edit, target, .. } if target == "src/a.rs")
        );
        assert!(
            matches!(&events[5], AgentEvent::ToolEnd { output, .. } if output == "update src/a.rs")
        );
        assert_eq!(outcome.text, "The file says hello.");
        assert_eq!(outcome.usage.tokens_in, 27983);
        assert_eq!(outcome.error, None);

        let failed = r#"{"type":"turn.failed","error":{"message":"usage limit reached"}}"#;
        let (_, outcome) = finish(HarnessKind::CodexCli, &[failed], Some(1), "");
        assert_eq!(outcome.error.as_deref(), Some("usage limit reached"));
    }

    #[test]
    fn parses_antigravity_stream() {
        let lines = [
            r#"{"event":"init","conversation_id":"c-1","init":{"cwd":"/work/proj"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"agent_response","usage":{"input_tokens":100,"output_tokens":10}}}"#,
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/work/proj/a.txt"}}}}"#,
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/work/proj/a.txt"}}}}"#,
            r#"{"event":"step_update","step_update":{"step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/work/proj/a.txt"},"output":"1 lines, 6 bytes"}}}"#,
            r#"{"event":"step_update","step_update":{"step_index":5,"state":"ACTIVE","step_type":"agent_response","text_delta":"I have read "}}"#,
            r#"{"event":"step_update","step_update":{"step_index":5,"state":"DONE","step_type":"agent_response","text_delta":"a.txt.\n","usage":{"input_tokens":20,"output_tokens":5}}}"#,
            r#"{"event":"result","result":{"conversation_id":"c-1","status":"SUCCESS","response":"I have read a.txt.","usage":{"input_tokens":120,"output_tokens":15}}}"#,
        ];
        let (events, outcome) = finish(HarnessKind::AntigravityCli, &lines, Some(0), "");
        assert_eq!(events[0], AgentEvent::Session { id: "c-1".into() });
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::ToolStart { .. }))
                .count(),
            1,
            "a tool step reported ACTIVE twice is one tool: {events:?}"
        );
        assert!(
            matches!(&events[2], AgentEvent::ToolStart { verb: ToolVerb::Read, target, id, .. } if target == "a.txt" && id == "step-2")
        );
        assert!(
            matches!(&events[3], AgentEvent::ToolEnd { output, error: false, .. } if output == "1 lines, 6 bytes")
        );
        assert!(events.contains(&AgentEvent::Text {
            text: "I have read a.txt.".into()
        }));
        assert_eq!(outcome.text, "I have read a.txt.");
        assert_eq!(
            outcome.usage,
            Usage {
                tokens_in: 120,
                tokens_out: 15,
                cost_usd: None
            }
        );
        assert_eq!(outcome.error, None);
    }

    #[test]
    fn antigravity_headless_denial_is_an_error() {
        let result = r#"{"event":"result","result":{"status":"SUCCESS","response":""}}"#;
        let stderr = "warning: --mode auto is not available because the terminal sandbox is not available on this host; continuing in the default mode.\n\
                      jetski: no output produced — a tool required the \"write_file\" permission that headless mode cannot prompt for, so it was auto-denied.\n";
        let (_, outcome) = finish(HarnessKind::AntigravityCli, &[result], Some(0), stderr);
        let err = outcome.error.unwrap();
        assert!(err.contains("\"write_file\""), "{err}");
        assert!(
            err.contains("the terminal sandbox is not available on this host"),
            "{err}"
        );
    }

    #[test]
    fn parses_opencode_stream() {
        let lines = [
            r#"{"type":"step_start","sessionID":"ses_1","part":{"type":"step-start"}}"#,
            r#"{"type":"tool_use","sessionID":"ses_1","part":{"callID":"c1","tool":"read","state":{"status":"running","input":{"filePath":"/work/proj/a.txt"}}}}"#,
            r#"{"type":"tool_use","sessionID":"ses_1","part":{"callID":"c1","tool":"read","state":{"status":"completed","input":{"filePath":"/work/proj/a.txt"},"output":"hello"}}}"#,
            r#"{"type":"text","sessionID":"ses_1","part":{"messageID":"m1","text":"It says hello."}}"#,
            r#"{"type":"step_finish","sessionID":"ses_1","part":{"tokens":{"input":10,"output":4,"cache":{"read":5,"write":1}},"cost":0.001}}"#,
        ];
        let (events, outcome) = finish(HarnessKind::OpenCode, &lines, Some(0), "");
        assert_eq!(events[0], AgentEvent::Session { id: "ses_1".into() });
        assert!(
            matches!(&events[1], AgentEvent::ToolStart { verb: ToolVerb::Read, target, .. } if target == "a.txt")
        );
        assert!(matches!(&events[2], AgentEvent::ToolEnd { output, .. } if output == "hello"));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::ToolStart { .. }))
                .count(),
            1,
            "a running call reported again is one tool: {events:?}"
        );
        assert_eq!(outcome.text, "It says hello.");
        assert_eq!(outcome.usage.tokens_in, 16);
        assert_eq!(outcome.usage.cost_usd, Some(0.001));

        let lines = [
            r#"{"type":"retry","sessionID":"ses_2","attempt":2,"error":{"type":"provider.transport","message":"ECONNREFUSED: Unable to connect."}}"#,
            r#"{"type":"error","sessionID":"ses_2","error":{"type":"provider.transport","message":"ECONNREFUSED: Unable to connect."}}"#,
        ];
        let (events, outcome) = finish(HarnessKind::OpenCode, &lines, Some(1), "");
        assert!(matches!(&events[1], AgentEvent::Log { text } if text.starts_with("retrying (2)")));
        assert_eq!(
            outcome.error.as_deref(),
            Some("ECONNREFUSED: Unable to connect.")
        );
    }

    #[test]
    fn non_json_lines_become_log_lines() {
        let events = run_lines(
            HarnessKind::CodexCli,
            &["", "  Warning: something  ", "{not json"],
        );
        assert_eq!(
            events,
            vec![
                AgentEvent::Log {
                    text: "Warning: something".into()
                },
                AgentEvent::Log {
                    text: "{not json".into()
                }
            ]
        );
    }

    #[test]
    fn describes_tools_across_clis() {
        let cwd = Path::new("/work/proj");
        let d = |name: &str, input: Value| describe_tool(name, &input, cwd);
        assert_eq!(
            d("Bash", serde_json::json!({"command": "cargo test"})),
            (ToolVerb::Run, "cargo test".into())
        );
        assert_eq!(
            d(
                "Edit",
                serde_json::json!({"file_path": "/work/proj/src/x.rs"})
            ),
            (ToolVerb::Edit, "src/x.rs".into())
        );
        assert_eq!(
            d("write_file", serde_json::json!({"Path": "/elsewhere/y"})),
            (ToolVerb::Write, "/elsewhere/y".into())
        );
        assert_eq!(
            d("Grep", serde_json::json!({"pattern": "fn main"})),
            (ToolVerb::Search, "fn main".into())
        );
        assert_eq!(
            d("WebSearch", serde_json::json!({"query": "rust"})),
            (ToolVerb::Search, "rust".into())
        );
        assert_eq!(
            d("WebFetch", serde_json::json!({"url": "https://x"})),
            (ToolVerb::Fetch, "https://x".into())
        );
        assert_eq!(d("TodoWrite", Value::Null), (ToolVerb::Plan, String::new()));
        assert_eq!(
            d("Task", serde_json::json!({"description": "look around"})),
            (ToolVerb::Delegate, "look around".into())
        );
        assert_eq!(
            d(
                "list_dir",
                serde_json::json!({"DirectoryPath": "/work/proj/src"})
            ),
            (ToolVerb::List, "src".into())
        );
        assert_eq!(
            d("mystery", Value::Null),
            (ToolVerb::Other, "mystery".into())
        );
        assert_eq!(
            d("invoke_subagent", serde_json::json!({"task": "x"})).0,
            ToolVerb::Delegate
        );
        assert_eq!(clean_command("/bin/bash -lc 'ls -la'"), "ls -la");
        assert_eq!(one_line(&"a ".repeat(200)).chars().count(), 160);
    }

    #[test]
    fn reads_model_lists() {
        let cache = br#"{"models":[{"slug":"gpt-a","visibility":"list"},{"slug":"gpt-hidden","visibility":"hide"},{"slug":"gpt-b"}]}"#;
        assert_eq!(codex_models(cache), ["gpt-a", "gpt-b"]);
        assert!(codex_models(b"not json").is_empty());
        let agy = "Fetching available models...\ngemini-4-neon-high\tGemini Neon (High)\ngemini-4-neon-low\tGemini Neon (Low)\n";
        assert_eq!(agy_models(agy), ["gemini-4-neon-high", "gemini-4-neon-low"]);
        let oc = "anthropic/claude-sonnet\nopenai/gpt-6\n\nsome warning text\n";
        assert_eq!(
            opencode_models(oc),
            ["anthropic/claude-sonnet", "openai/gpt-6"]
        );
        assert_eq!(list_models(HarnessKind::ClaudeCode, None)[0], "opus");
        assert!(list_models(HarnessKind::OpenCode, None).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn model_listing_gives_up_on_a_hanging_cli() {
        let sh = Path::new("/bin/sh");
        assert_eq!(
            output_within(sh, &["-c", "echo a/b"], Duration::from_secs(5)).as_deref(),
            Some("a/b\n")
        );
        assert_eq!(
            output_within(sh, &["-c", "exit 3"], Duration::from_secs(5)),
            None
        );
        let started = std::time::Instant::now();
        assert_eq!(
            output_within(sh, &["-c", "sleep 30"], Duration::from_millis(200)),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn ids_round_trip() {
        for e in Effort::ALL {
            assert_eq!(Effort::from_id(e.id()), Some(e));
        }
        for a in Access::ALL {
            assert_eq!(Access::from_id(a.id()), Some(a));
        }
        let ev = AgentEvent::ToolEnd {
            id: "1".into(),
            output: "o".into(),
            error: false,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(serde_json::from_str::<AgentEvent>(&json).unwrap(), ev);
    }

    #[cfg(unix)]
    fn script_run(script: &str, harness: HarnessKind) -> (AgentRun, mpsc::Receiver<AgentEvent>) {
        let inv = Invocation {
            args: vec!["-c".into(), script.into()],
            stdin: Some("the prompt".into()),
            env: vec![],
        };
        spawn_run(
            Path::new("/bin/sh"),
            &inv,
            Path::new("/"),
            parser(harness, Path::new("/")),
        )
        .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn run_streams_events_and_ends_with_finished() {
        // The script echoes its stdin back as the answer, like a CLI reading the prompt.
        let script = r#"read p; echo '{"type":"system","subtype":"init","session_id":"s-9"}'; printf '{"type":"result","subtype":"success","result":"%s","usage":{}}\n' "$p"; echo oops >&2"#;
        let (_run, rx) = script_run(script, HarnessKind::ClaudeCode);
        let events: Vec<AgentEvent> = rx.iter().collect();
        assert_eq!(
            events.first(),
            Some(&AgentEvent::Session { id: "s-9".into() })
        );
        match events.last() {
            Some(AgentEvent::Finished(o)) => {
                assert_eq!(o.text, "the prompt");
                assert_eq!(o.error, None);
                assert!(!o.stopped);
            }
            other => panic!("expected Finished, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn stopping_a_finished_run_changes_nothing() {
        let (run, rx) = script_run("read p; echo done", HarnessKind::CodexCli);
        let events: Vec<AgentEvent> = rx.iter().collect();
        assert!(matches!(events.last(), Some(AgentEvent::Finished(o)) if !o.stopped));
        // The child is reaped: neither call may signal its (possibly reused) id.
        assert!(run.child.lock().unwrap().is_none());
        run.stop();
        run.terminate();
        assert!(!run.stopped.load(Ordering::SeqCst));
    }

    #[cfg(unix)]
    #[test]
    fn a_process_left_holding_the_pipe_does_not_keep_the_run_open() {
        // The CLI exits at once; the background `sleep` it leaves keeps stdout open.
        let script = r#"sleep 6 & echo '{"thread_id":"x","type":"thread.started"}'"#;
        let (_run, rx) = script_run(script, HarnessKind::CodexCli);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            AgentEvent::Session { id: "x".into() }
        );
        match rx
            .recv_timeout(PIPE_LINGER + Duration::from_secs(2))
            .unwrap()
        {
            AgentEvent::Finished(o) => {
                assert!(!o.stopped);
                assert_eq!(o.error, None);
            }
            other => panic!("expected Finished, got {other:?}"),
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "the channel closes after Finished"
        );
    }

    #[cfg(unix)]
    #[test]
    fn output_closed_before_exit_still_ends_the_run() {
        // stdout closes first; the CLI exits a moment later.
        let script = r#"echo '{"thread_id":"x","type":"thread.started"}'; exec >&-; sleep 0.3"#;
        let (_run, rx) = script_run(script, HarnessKind::CodexCli);
        let events: Vec<AgentEvent> = rx.iter().collect();
        assert_eq!(
            events.first(),
            Some(&AgentEvent::Session { id: "x".into() })
        );
        assert!(matches!(events.last(), Some(AgentEvent::Finished(o)) if o.error.is_none()));
    }

    #[cfg(unix)]
    #[test]
    fn stop_ends_the_run_as_stopped() {
        let script = r#"echo '{"thread_id":"x","type":"thread.started"}'; sleep 30 & wait"#;
        let (run, rx) = script_run(script, HarnessKind::CodexCli);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            AgentEvent::Session { id: "x".into() }
        );
        run.stop();
        // Racing the stop's thread, or after it: never signals the reaped child again.
        run.terminate();
        run.terminate();
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            AgentEvent::Finished(o) => {
                assert!(o.stopped);
                assert_eq!(o.error, None);
            }
            other => panic!("expected Finished, got {other:?}"),
        }
    }
}
