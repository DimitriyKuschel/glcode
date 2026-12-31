//! AI Agents via installed CLI harnesses (Claude Code, Codex CLI, Antigravity CLI, OpenCode),
//! multi-session manager, git worktree isolation spec, and GLCode MCP Server.

use std::fs;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use glcode_index::search::{IndexState, SearchScope};
use glcode_index::trigram::FindOptions;
use glcode_index::WorkspaceIndex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HarnessKind {
    ClaudeCode,
    CodexCli,
    AntigravityCli,
    OpenCode,
}

impl HarnessKind {
    pub const ALL: [HarnessKind; 4] = [
        Self::ClaudeCode,
        Self::CodexCli,
        Self::AntigravityCli,
        Self::OpenCode,
    ];

    pub fn binary_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::CodexCli => "codex",
            Self::AntigravityCli => "agy",
            Self::OpenCode => "opencode",
        }
    }

    /// The harness whose [`binary_name`](Self::binary_name) is `name`.
    pub fn from_binary_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.binary_name() == name)
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::CodexCli => "Codex CLI",
            Self::AntigravityCli => "Antigravity CLI",
            Self::OpenCode => "OpenCode",
        }
    }

    /// Builds interactive CLI arguments for launching this harness with an optional
    /// initial task prompt so the agent starts working on the prompt immediately
    /// while remaining in an interactive session.
    pub fn interactive_launch_args(self, initial_prompt: &str) -> Vec<String> {
        let prompt = initial_prompt.trim();
        if prompt.is_empty() {
            return Vec::new();
        }
        match self {
            // `agy --prompt-interactive <prompt>` runs the initial prompt interactively
            // and keeps the CLI session open for follow-up turns.
            Self::AntigravityCli => {
                vec![format!("--prompt-interactive={prompt}")]
            }
            // The OpenCode TUI starts with `--prompt` submitted.
            Self::OpenCode => vec![format!("--prompt={prompt}")],
            // Claude Code and Codex CLI take the initial interactive prompt positionally.
            Self::ClaudeCode | Self::CodexCli => positional(prompt),
        }
    }

    /// Builds non-interactive print-mode CLI arguments for automated single-turn tasks
    /// such as AI code review (output is captured from stdout and parsed by GLCode).
    pub fn print_review_args(self, prompt: &str) -> Vec<String> {
        let prompt = prompt.trim();
        match self {
            Self::AntigravityCli => {
                let mut v = vec![
                    "--print".to_string(),
                    "--output-format".to_string(),
                    "text".to_string(),
                ];
                v.extend(positional(prompt));
                v
            }
            Self::ClaudeCode => {
                let mut v = vec!["-p".to_string()];
                v.extend(positional(prompt));
                v
            }
            Self::CodexCli => {
                let mut v = vec!["exec".to_string()];
                v.extend(positional(prompt));
                v
            }
            Self::OpenCode => {
                let mut v = vec!["run".to_string()];
                v.extend(positional(prompt));
                v
            }
        }
    }
}

/// A prompt passed as a positional argument. One that starts with `-` would be parsed as an
/// option, so it is preceded by the conventional end-of-options marker `--`.
fn positional(prompt: &str) -> Vec<String> {
    if prompt.starts_with('-') {
        vec!["--".to_string(), prompt.to_string()]
    } else {
        vec![prompt.to_string()]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedHarness {
    pub kind: HarnessKind,
    pub binary: String,
    pub installed_path: Option<String>,
    pub version: Option<String>,
    pub supports_acp: bool,
}

/// Fast detection of the agent CLIs (`PATH` plus the installers' usual directories, zero
/// subprocess spawns) used during project startup so slow CLI `--version` probes never stall
/// workspace loading.
pub fn detect_ai_harnesses_fast() -> Vec<DetectedHarness> {
    HarnessKind::ALL
        .into_iter()
        .map(|kind| DetectedHarness {
            kind,
            binary: kind.binary_name().to_string(),
            installed_path: installed_path(kind),
            version: None,
            supports_acp: true,
        })
        .collect()
}

fn installed_path(kind: HarnessKind) -> Option<String> {
    crate::agent_run::find_harness(kind).map(|p| p.display().to_string())
}

/// Detects the agent CLIs and probes their versions in parallel.
pub fn detect_ai_harnesses() -> Vec<DetectedHarness> {
    std::thread::scope(|s| {
        let handles: Vec<_> = HarnessKind::ALL
            .into_iter()
            .map(|kind| {
                s.spawn(move || {
                    let bin = kind.binary_name();
                    let installed_path = installed_path(kind);
                    let version = installed_path.as_ref().and_then(|p| {
                        Command::new(p)
                            .arg("--version")
                            .output()
                            .ok()
                            .and_then(|o| {
                                let s = String::from_utf8_lossy(&o.stdout);
                                let line = s.lines().next()?.trim();
                                if line.is_empty() {
                                    None
                                } else {
                                    Some(line.to_string())
                                }
                            })
                    });
                    DetectedHarness {
                        kind,
                        binary: bin.to_string(),
                        installed_path,
                        version,
                        supports_acp: true,
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentSessionStatus {
    Running,
    WaitingApproval,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub id: String,
    pub harness: HarnessKind,
    pub task_title: String,
    pub status: AgentSessionStatus,
    pub worktree_path: Option<String>,
    pub tokens_used: u64,
    pub command_log: Vec<String>,
    pub proposed_diff: Option<String>,
}

/// Multi-agent session coordinator supporting concurrent agents & file exclusion rules.
#[derive(Debug, Default)]
pub struct AgentSessionManager {
    pub sessions: Vec<AgentSession>,
    pub offline_mode: bool,
    pub excluded_patterns: Vec<String>,
    next_seq: u64,
}

impl AgentSessionManager {
    pub fn new(excluded_patterns: Vec<String>, offline_mode: bool) -> Self {
        Self {
            sessions: Vec::new(),
            offline_mode,
            excluded_patterns,
            next_seq: 1,
        }
    }

    pub fn start_session(
        &mut self,
        harness: HarnessKind,
        task_title: impl Into<String>,
        worktree_path: Option<String>,
    ) -> Result<&AgentSession, String> {
        if self.offline_mode {
            return Err("AI agents are disabled because AI Offline Mode is enabled".into());
        }
        let id = format!("agent-{}-{}", harness.binary_name(), self.next_seq);
        self.next_seq += 1;
        self.sessions.push(AgentSession {
            id,
            harness,
            task_title: task_title.into(),
            status: AgentSessionStatus::Running,
            worktree_path,
            tokens_used: 0,
            command_log: Vec::new(),
            proposed_diff: None,
        });
        Ok(self.sessions.last().unwrap())
    }

    /// Enforces the AI exclusion globs (`.env`, `.env.*`, `*.key`, `*.pem`, `*secret*`, ...)
    /// before sharing file context with an AI harness. See [`is_path_excluded`].
    pub fn is_file_excluded(&self, rel_path: &str) -> bool {
        is_path_excluded(&self.excluded_patterns, rel_path)
    }
}

/// `true` when `rel_path` matches one of the exclusion `patterns`.
///
/// Patterns are real globs, matched case-insensitively (`KEY.PEM` is still a key): a pattern
/// without `/` is matched against every path component (`*secret*` hides
/// `config/secrets/x.yml` and `client_secret.json`), a pattern with `/` against the whole
/// relative path (`config/*.key`, `**/credentials.json`).
pub fn is_path_excluded(patterns: &[String], rel_path: &str) -> bool {
    let rel = rel_path.trim_start_matches("./").replace('\\', "/");
    patterns.iter().any(|pat| {
        let pat = pat.trim();
        if pat.is_empty() {
            return false;
        }
        let Ok(glob) = globset::GlobBuilder::new(pat)
            .case_insensitive(true)
            .literal_separator(true)
            .build()
        else {
            return false;
        };
        let m = glob.compile_matcher();
        if pat.contains('/') {
            m.is_match(&rel)
        } else {
            rel.split('/').any(|component| m.is_match(component))
        }
    })
}

/// GLCode MCP Server (JSON-RPC 2.0 over stdio) exposing IDE workspace context & tools to AI harnesses.
pub struct McpServer<'a> {
    index: &'a WorkspaceIndex,
    excluded_patterns: Vec<String>,
}

/// Largest file `read_file` returns to an AI harness.
pub const MCP_MAX_READ_BYTES: u64 = 1024 * 1024;

impl<'a> McpServer<'a> {
    pub fn new(index: &'a WorkspaceIndex, excluded_patterns: Vec<String>) -> Self {
        Self {
            index,
            excluded_patterns,
        }
    }

    /// Reads a workspace file for `read_file`, refusing anything outside the workspace:
    /// absolute paths, `..` components, and symlinks that resolve outside the root (or onto an
    /// excluded file) are rejected, and large files are not loaded.
    fn read_workspace_file(&self, rel: &str) -> Result<String, String> {
        use std::path::Component;
        let denied = || format!("access denied for excluded or unsafe path `{rel}`");
        let rel_path = Path::new(rel);
        if rel.is_empty()
            || rel_path
                .components()
                .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
            || is_path_excluded(&self.excluded_patterns, rel)
        {
            return Err(denied());
        }
        let root = fs::canonicalize(self.index.root()).map_err(|e| e.to_string())?;
        let abs = fs::canonicalize(root.join(rel_path)).map_err(|e| e.to_string())?;
        let Ok(resolved_rel) = abs.strip_prefix(&root) else {
            return Err(denied());
        };
        if is_path_excluded(&self.excluded_patterns, &resolved_rel.to_string_lossy()) {
            return Err(denied());
        }
        let meta = fs::metadata(&abs).map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err(format!("`{rel}` is not a file"));
        }
        if meta.len() > MCP_MAX_READ_BYTES {
            return Err(format!(
                "`{rel}` is {} bytes; read_file is limited to {MCP_MAX_READ_BYTES} bytes",
                meta.len()
            ));
        }
        fs::read_to_string(&abs).map_err(|e| e.to_string())
    }

    /// Processes a single JSON-RPC 2.0 request line and returns an optional JSON response object.
    pub fn handle_json_rpc(&self, req: &serde_json::Value) -> Option<serde_json::Value> {
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = req
            .get("params")
            .cloned()
            .unwrap_or(serde_json::Value::Null);

        let result = match method {
            "initialize" => Ok(serde_json::json!({
                "protocolVersion": "2024-11-05",
                "serverInfo": { "name": "glcode-mcp", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "tools": {} }
            })),
            "notifications/initialized" => return None,
            "tools/list" => Ok(serde_json::json!({
                "tools": [
                    { "name": "search_everywhere", "description": "CamelHump search across files, types, symbols, endpoints, actions" },
                    { "name": "find_in_files", "description": "Trigram-accelerated workspace text search" },
                    { "name": "list_endpoints", "description": "List discovered HTTP routes across frameworks" },
                    { "name": "list_run_markers", "description": "List gutter runnable tests, subtests, and entrypoints" },
                    { "name": "read_file", "description": "Read a workspace file (honoring secret exclusion globs)" },
                    { "name": "project_summary", "description": "Return indexed file/symbol/marker counts" }
                ]
            })),
            "tools/call" => self.call_tool(&params),
            other => Err(format!("unknown MCP method `{other}`")),
        };

        let id = id?;
        match result {
            Ok(val) => Some(serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": val })),
            Err(msg) => Some(serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": msg }
            })),
        }
    }

    fn call_tool(&self, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or("missing tool name")?;
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));

        let payload = match name {
            "search_everywhere" => {
                let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let scope = args
                    .get("scope")
                    .and_then(|v| v.as_str())
                    .and_then(SearchScope::parse)
                    .unwrap_or(SearchScope::All);
                let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(15) as usize;
                let mut resp = self
                    .index
                    .search_everywhere(q, scope, IndexState::Smart, limit);
                resp.hits.retain(|h| {
                    h.file_path
                        .as_deref()
                        .is_none_or(|p| !is_path_excluded(&self.excluded_patterns, p))
                });
                serde_json::to_value(resp).unwrap()
            }
            "find_in_files" => {
                let pat = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
                let mut rep = self.index.find_in_files(pat, &FindOptions::default());
                // Excluded files (e.g. a non-ignored `.env`) must not leak line by line.
                rep.matches
                    .retain(|m| !is_path_excluded(&self.excluded_patterns, &m.rel_path));
                serde_json::to_value(rep).unwrap()
            }
            "list_endpoints" => serde_json::to_value(&self.index.metadata().endpoints).unwrap(),
            "list_run_markers" => serde_json::to_value(self.index.run_markers()).unwrap(),
            "read_file" => {
                let rel = args
                    .get("rel_path")
                    .and_then(|v| v.as_str())
                    .ok_or("missing rel_path")?;
                let content = self.read_workspace_file(rel)?;
                serde_json::json!({ "rel_path": rel, "content": content })
            }
            "project_summary" => serde_json::json!({
                "root": self.index.root(),
                "files": self.index.files().len(),
                "symbols": self.index.symbols().len(),
                "run_markers": self.index.run_markers().len(),
                "endpoints": self.index.metadata().endpoints.len(),
            }),
            other => return Err(format!("unknown tool `{other}`")),
        };

        Ok(serde_json::json!({
            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }]
        }))
    }

    /// Runs a line-delimited JSON-RPC stdio loop for MCP clients.
    pub fn serve_stdio<R: BufRead, W: Write>(
        &self,
        mut reader: R,
        mut writer: W,
    ) -> io::Result<()> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(req) = serde_json::from_str::<serde_json::Value>(trimmed) {
                if let Some(resp) = self.handle_json_rpc(&req) {
                    writeln!(
                        writer,
                        "{}",
                        serde_json::to_string(&resp).unwrap_or_default()
                    )?;
                    writer.flush()?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glcode_index::scanner::ScanConfig;

    #[test]
    fn enforces_offline_mode_secret_exclusions_and_serves_mcp_tools() {
        let mut mgr = AgentSessionManager::new(vec![".env".into(), "*.key".into()], false);
        assert!(mgr.is_file_excluded(".env"));
        assert!(mgr.is_file_excluded("certs/server.key"));
        assert!(!mgr.is_file_excluded("src/main.rs"));

        let s1 = mgr
            .start_session(
                HarnessKind::AntigravityCli,
                "Implement MCP",
                Some("/tmp/wt1".into()),
            )
            .unwrap();
        assert_eq!(s1.status, AgentSessionStatus::Running);

        let mut offline_mgr = AgentSessionManager::new(vec![], true);
        assert!(offline_mgr
            .start_session(HarnessKind::ClaudeCode, "test", None)
            .is_err());

        // Test MCP server against fixture workspace.
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/sample-go-app");
        let (index, _) = WorkspaceIndex::build(&fixture, &ScanConfig::default()).unwrap();
        let mcp = McpServer::new(&index, vec![".env".into()]);

        let init = mcp
            .handle_json_rpc(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize"}))
            .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "glcode-mcp");

        let denied = mcp
            .handle_json_rpc(&serde_json::json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"read_file","arguments":{"rel_path":".env"}}
            }))
            .unwrap();
        assert!(denied.get("error").is_some());

        let summary = mcp
            .handle_json_rpc(&serde_json::json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"project_summary","arguments":{}}
            }))
            .unwrap();
        assert!(summary["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"files\": 4"));
    }

    #[test]
    fn builds_interactive_launch_args_for_all_harnesses() {
        assert!(HarnessKind::AntigravityCli
            .interactive_launch_args("   ")
            .is_empty());
        assert_eq!(
            HarnessKind::AntigravityCli.interactive_launch_args("Fix Asana sync"),
            vec!["--prompt-interactive=Fix Asana sync"]
        );
        assert_eq!(
            HarnessKind::ClaudeCode.interactive_launch_args("Fix Asana sync"),
            vec!["Fix Asana sync"]
        );
        assert_eq!(
            HarnessKind::CodexCli.interactive_launch_args("Fix Asana sync"),
            vec!["Fix Asana sync"]
        );
        assert_eq!(
            HarnessKind::AntigravityCli.print_review_args("Review diff"),
            vec!["--print", "--output-format", "text", "Review diff"]
        );
        assert_eq!(
            HarnessKind::ClaudeCode.print_review_args("Review diff"),
            vec!["-p", "Review diff"]
        );
        assert_eq!(
            HarnessKind::CodexCli.print_review_args("Review diff"),
            vec!["exec", "Review diff"]
        );
        assert_eq!(
            HarnessKind::OpenCode.interactive_launch_args("-x"),
            vec!["--prompt=-x"]
        );
        assert_eq!(
            HarnessKind::OpenCode.print_review_args("-x"),
            vec!["run", "--", "-x"]
        );
        for kind in HarnessKind::ALL {
            assert_eq!(
                HarnessKind::from_binary_name(kind.binary_name()),
                Some(kind)
            );
        }
    }

    #[test]
    fn exclusion_globs_match_real_world_secret_files() {
        let pats: Vec<String> = crate::settings::AiSettings::default().excluded_file_globs;
        for p in [
            ".env",
            "app/.env.local",
            "certs/server.PEM",
            "deploy/id.key",
            "config/secrets.yaml",
            "client_secret.json",
            "infra/secrets/db.txt",
        ] {
            assert!(is_path_excluded(&pats, p), "{p} should be excluded");
        }
        for p in ["src/main.rs", "README.md", "envoy.yaml"] {
            assert!(!is_path_excluded(&pats, p), "{p} should be allowed");
        }
        assert!(is_path_excluded(
            &["config/*.key".to_string()],
            "config/a.key"
        ));
        assert!(!is_path_excluded(
            &["config/*.key".to_string()],
            "config/sub/a.key"
        ));
    }

    #[test]
    fn mcp_read_file_stays_inside_the_workspace() {
        let dir = std::env::temp_dir().join(format!("glcode-mcp-confine-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        fs::write(dir.join(".env"), "TOKEN=abc\n").unwrap();
        let outside =
            std::env::temp_dir().join(format!("glcode-mcp-outside-{}", std::process::id()));
        fs::write(&outside, "secret outside").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, dir.join("src/notes.txt")).unwrap();
        let (index, _) = WorkspaceIndex::build(&dir, &ScanConfig::default()).unwrap();
        let server = McpServer::new(
            &index,
            crate::settings::AiSettings::default().excluded_file_globs,
        );
        let call = |rel: &str| {
            server
                .handle_json_rpc(&serde_json::json!({
                    "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"name": "read_file", "arguments": {"rel_path": rel}}
                }))
                .unwrap()
                .to_string()
        };
        assert!(call("src/lib.rs").contains("pub fn ok"));
        for bad in [
            outside.to_string_lossy().to_string(),
            "../x".into(),
            ".env".into(),
        ] {
            let out = call(&bad);
            assert!(
                !out.contains("secret outside") && !out.contains("TOKEN=abc"),
                "{bad}: {out}"
            );
        }
        #[cfg(unix)]
        assert!(!call("src/notes.txt").contains("secret outside"));
        let found = server
            .handle_json_rpc(&serde_json::json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": {"name": "find_in_files", "arguments": {"pattern": "TOKEN"}}
            }))
            .unwrap()
            .to_string();
        assert!(!found.contains("TOKEN=abc"), "{found}");
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_file(&outside);
    }
}
