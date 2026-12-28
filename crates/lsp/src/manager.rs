//! Non-blocking multi-server LSP 3.17+ manager.
//!
//! Spawns each language server (`gopls`, `rust-analyzer`, `typescript-language-server`,
//! `basedpyright`, `ruff`, `phpactor`/`intelephense`, `jdtls`, etc.) on a dedicated
//! background worker thread so the UI never blocks on server startup or slow requests.
//! Supports both non-blocking event polling (diagnostics, inlay hints, async completions)
//! and bounded-timeout queries for interactive navigation & refactoring.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::client::{
    resolve_server_binary, LspClient, LspCodeAction, LspCompletionItem, LspDocumentHighlight,
    LspInlayHint, LspLocation, LspPrepareRename, LspSignatureHelp, LspTextEdit, LspWorkspaceEdit,
    PublishedDiagnostics, WatchedFileChange,
};
use crate::registry::{servers_for_language, LspServerSpec};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerState {
    Starting,
    Ready,
    Unavailable,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerStatus {
    pub id: String,
    pub display_name: String,
    pub language_id: String,
    pub state: ServerState,
    pub version: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub enum LspEvent {
    StatusChanged(ServerStatus),
    /// Per-document diagnostic replacements; an empty list clears that document.
    Diagnostics {
        server_id: String,
        published: Vec<PublishedDiagnostics>,
    },
    InlayHints {
        rel_path: String,
        hints: Vec<LspInlayHint>,
    },
    Completion {
        request_id: u64,
        rel_path: String,
        items: Vec<LspCompletionItem>,
    },
    Hover {
        request_id: u64,
        rel_path: String,
        markdown: Option<String>,
    },
    SignatureHelp {
        request_id: u64,
        rel_path: String,
        help: Option<LspSignatureHelp>,
    },
}

enum WorkerCmd {
    /// The client's reader thread received diagnostics: publish them now.
    FlushDiagnostics,
    DidOpen {
        abs_path: PathBuf,
        language_id: String,
        version: i64,
        text: String,
    },
    DidChange {
        abs_path: PathBuf,
        version: i64,
        text: String,
    },
    DidSave {
        abs_path: PathBuf,
    },
    DidClose {
        abs_path: PathBuf,
    },
    DidChangeWatchedFiles {
        changes: Arc<[WatchedFileChange]>,
    },
    CompletionAsync {
        request_id: u64,
        rel_path: String,
        abs_path: PathBuf,
        line: u32,
        col: u32,
    },
    CompletionSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        reply: SyncSender<Vec<LspCompletionItem>>,
    },
    HoverAsync {
        request_id: u64,
        rel_path: String,
        abs_path: PathBuf,
        line: u32,
        col: u32,
    },
    HoverSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        reply: SyncSender<Option<String>>,
    },
    SignatureHelpSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        reply: SyncSender<Option<LspSignatureHelp>>,
    },
    DefinitionSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        reply: SyncSender<Vec<LspLocation>>,
    },
    TypeDefinitionSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        reply: SyncSender<Vec<LspLocation>>,
    },
    ImplementationSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        reply: SyncSender<Vec<LspLocation>>,
    },
    ReferencesSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        include_decl: bool,
        reply: SyncSender<Vec<LspLocation>>,
    },
    DocumentHighlightSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        reply: SyncSender<Vec<LspDocumentHighlight>>,
    },
    PrepareRenameSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        reply: SyncSender<Option<LspPrepareRename>>,
    },
    RenameSync {
        abs_path: PathBuf,
        line: u32,
        col: u32,
        new_name: String,
        reply: SyncSender<Option<LspWorkspaceEdit>>,
    },
    CodeActionsSync {
        abs_path: PathBuf,
        start_line: u32,
        start_col: u32,
        end_line: u32,
        end_col: u32,
        reply: SyncSender<Vec<LspCodeAction>>,
    },
    FormattingSync {
        abs_path: PathBuf,
        tab_size: usize,
        insert_spaces: bool,
        reply: SyncSender<Option<Vec<LspTextEdit>>>,
    },
    InlayHintsAsync {
        rel_path: String,
        abs_path: PathBuf,
        start_line: u32,
        end_line: u32,
    },
    Shutdown,
}

struct RunningServer {
    spec: LspServerSpec,
    /// Number of this worker ([`WorkerEvents`]).
    worker: u64,
    tx: Sender<WorkerCmd>,
    _handle: JoinHandle<()>,
}

/// Manages live LSP server workers for a workspace.
pub struct LspManager {
    workspace_root: PathBuf,
    php_server_choice: String,
    enabled: bool,
    isolated_cache: bool,
    servers: HashMap<String, RunningServer>,
    statuses: BTreeMap<String, ServerStatus>,
    opened_docs: HashMap<PathBuf, (String, i64, String)>,
    ev_tx: Sender<(u64, LspEvent)>,
    ev_rx: Receiver<(u64, LspEvent)>,
    next_worker: u64,
    next_request_id: u64,
    /// Automatic restarts per server id after a crash (bounded to avoid crash loops).
    restarts: HashMap<String, u32>,
}

/// Restarts allowed after a server crashes before it stays `Failed`.
const MAX_AUTO_RESTARTS: u32 = 3;

impl LspManager {
    pub fn new(workspace_root: PathBuf, php_server_choice: String, enabled: bool) -> Self {
        Self::new_with_cache_mode(workspace_root, php_server_choice, enabled, false)
    }

    pub fn new_with_cache_mode(
        workspace_root: PathBuf,
        php_server_choice: String,
        enabled: bool,
        isolated_cache: bool,
    ) -> Self {
        let (ev_tx, ev_rx) = mpsc::channel();
        Self {
            workspace_root,
            php_server_choice,
            enabled,
            isolated_cache,
            servers: HashMap::new(),
            statuses: BTreeMap::new(),
            opened_docs: HashMap::new(),
            ev_tx,
            ev_rx,
            next_worker: 1,
            next_request_id: 1,
            restarts: HashMap::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if enabled {
            let docs: Vec<(PathBuf, String, i64, String)> = self
                .opened_docs
                .iter()
                .map(|(p, (l, v, t))| (p.clone(), l.clone(), *v, t.clone()))
                .collect();
            for (path, lang, ver, text) in docs {
                self.ensure_language_started(&lang);
                self.broadcast_for_language(&lang, || WorkerCmd::DidOpen {
                    abs_path: path.clone(),
                    language_id: lang.clone(),
                    version: ver,
                    text: text.clone(),
                });
            }
        }
    }

    /// Ensures the highest-priority installed LSP server for `language_id` is running.
    pub fn ensure_language_started(&mut self, language_id: &str) {
        if !self.enabled || language_id.is_empty() {
            return;
        }
        let specs = servers_for_language(language_id, &self.php_server_choice);
        for spec in specs {
            if self.servers.contains_key(&spec.id) || self.statuses.contains_key(&spec.id) {
                continue;
            }
            if resolve_server_binary(&spec.binary).is_none() {
                self.statuses.insert(
                    spec.id.clone(),
                    ServerStatus {
                        id: spec.id.clone(),
                        display_name: spec.display_name.clone(),
                        language_id: language_id.to_string(),
                        state: ServerState::Unavailable,
                        version: None,
                        detail: format!("`{}` not found in PATH", spec.binary),
                    },
                );
                continue;
            }
            self.spawn_worker(spec, language_id.to_string());
        }
    }

    fn spawn_worker(&mut self, spec: LspServerSpec, language_id: String) {
        let status = ServerStatus {
            id: spec.id.clone(),
            display_name: spec.display_name.clone(),
            language_id: language_id.clone(),
            state: ServerState::Starting,
            version: None,
            detail: "Starting…".into(),
        };
        self.statuses.insert(spec.id.clone(), status.clone());
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let worker = self.next_worker;
        self.next_worker += 1;
        let ev_tx = WorkerEvents {
            worker,
            tx: self.ev_tx.clone(),
        };
        let root = self.workspace_root.clone();
        let spec_clone = spec.clone();

        // Pre-seed already open documents for this server.
        let initial_docs: Vec<(PathBuf, String, i64, String)> = self
            .opened_docs
            .iter()
            .filter(|(_, (lang, _, _))| {
                spec_clone
                    .languages
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case(lang))
            })
            .map(|(p, (l, v, t))| (p.clone(), l.clone(), *v, t.clone()))
            .collect();

        let isolated_cache = self.isolated_cache;
        let wake_tx = cmd_tx.clone();
        let handle = thread::Builder::new()
            .name(format!("glcode-lsp-{}", spec.id))
            .spawn(move || {
                run_worker(
                    root,
                    spec_clone,
                    language_id,
                    isolated_cache,
                    initial_docs,
                    WorkerChannels {
                        cmd_rx,
                        wake_tx,
                        ev_tx,
                    },
                );
            })
            .expect("spawn lsp worker thread");

        self.servers.insert(
            spec.id.clone(),
            RunningServer {
                spec,
                worker,
                tx: cmd_tx,
                _handle: handle,
            },
        );
    }

    fn primary_server_tx(&self, language_id: &str) -> Option<&Sender<WorkerCmd>> {
        if !self.enabled {
            return None;
        }
        let mut best: Option<(u8, &Sender<WorkerCmd>)> = None;
        for srv in self.servers.values() {
            if !srv
                .spec
                .languages
                .iter()
                .any(|l| l.eq_ignore_ascii_case(language_id))
            {
                continue;
            }
            if matches!(
                self.statuses.get(&srv.spec.id).map(|s| s.state),
                Some(ServerState::Failed | ServerState::Unavailable)
            ) {
                continue;
            }
            if best.is_none_or(|(prio, _)| srv.spec.priority > prio) {
                best = Some((srv.spec.priority, &srv.tx));
            }
        }
        best.map(|(_, tx)| tx)
    }

    fn broadcast_for_language(&self, language_id: &str, mut mk: impl FnMut() -> WorkerCmd) {
        if !self.enabled {
            return;
        }
        for srv in self.servers.values() {
            if srv
                .spec
                .languages
                .iter()
                .any(|l| l.eq_ignore_ascii_case(language_id))
            {
                let _ = srv.tx.send(mk());
            }
        }
    }

    pub fn notify_open(&mut self, abs_path: &Path, language_id: &str, text: &str) {
        let ver = 1i64;
        self.opened_docs.insert(
            abs_path.to_path_buf(),
            (language_id.to_string(), ver, text.to_string()),
        );
        self.ensure_language_started(language_id);
        self.broadcast_for_language(language_id, || WorkerCmd::DidOpen {
            abs_path: abs_path.to_path_buf(),
            language_id: language_id.to_string(),
            version: ver,
            text: text.to_string(),
        });
    }

    pub fn notify_change(&mut self, abs_path: &Path, language_id: &str, text: &str) {
        // `didChange` needs a matching `didOpen`: servers ignore changes to a document they
        // were never told about, so such a document is opened instead.
        let Some(ver) = self.opened_docs.get(abs_path).map(|(_, v, _)| v + 1) else {
            self.notify_open(abs_path, language_id, text);
            return;
        };
        self.opened_docs.insert(
            abs_path.to_path_buf(),
            (language_id.to_string(), ver, text.to_string()),
        );
        self.ensure_language_started(language_id);
        self.broadcast_for_language(language_id, || WorkerCmd::DidChange {
            abs_path: abs_path.to_path_buf(),
            version: ver,
            text: text.to_string(),
        });
    }

    pub fn notify_save(&mut self, abs_path: &Path, language_id: &str) {
        self.broadcast_for_language(language_id, || WorkerCmd::DidSave {
            abs_path: abs_path.to_path_buf(),
        });
    }

    pub fn notify_close(&mut self, abs_path: &Path, language_id: &str) {
        // `didClose` needs a matching `didOpen` (large files are never opened).
        if self.opened_docs.remove(abs_path).is_none() {
            return;
        }
        self.broadcast_for_language(language_id, || WorkerCmd::DidClose {
            abs_path: abs_path.to_path_buf(),
        });
    }

    /// Tells every running server about files that changed on disk without going through the
    /// editor; each one receives only the files it watches
    /// ([`LspClient::did_change_watched_files`]).
    pub fn notify_watched_files(&self, changes: Vec<WatchedFileChange>) {
        if !self.enabled || changes.is_empty() {
            return;
        }
        let changes: Arc<[WatchedFileChange]> = changes.into();
        for srv in self.servers.values() {
            let _ = srv.tx.send(WorkerCmd::DidChangeWatchedFiles {
                changes: Arc::clone(&changes),
            });
        }
    }

    pub fn request_inlay_hints_async(
        &self,
        rel_path: &str,
        abs_path: &Path,
        language_id: &str,
        start_line: u32,
        end_line: u32,
    ) {
        if let Some(tx) = self.primary_server_tx(language_id) {
            let _ = tx.send(WorkerCmd::InlayHintsAsync {
                rel_path: rel_path.to_string(),
                abs_path: abs_path.to_path_buf(),
                start_line,
                end_line,
            });
        }
    }

    pub fn request_completion_async(
        &mut self,
        rel_path: &str,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
    ) -> Option<u64> {
        let tx = self.primary_server_tx(language_id)?.clone();
        let req_id = self.next_request_id;
        self.next_request_id += 1;
        let _ = tx.send(WorkerCmd::CompletionAsync {
            request_id: req_id,
            rel_path: rel_path.to_string(),
            abs_path: abs_path.to_path_buf(),
            line,
            col,
        });
        Some(req_id)
    }

    pub fn request_hover_async(
        &mut self,
        rel_path: &str,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
    ) -> Option<u64> {
        let tx = self.primary_server_tx(language_id)?.clone();
        let req_id = self.next_request_id;
        self.next_request_id += 1;
        let _ = tx.send(WorkerCmd::HoverAsync {
            request_id: req_id,
            rel_path: rel_path.to_string(),
            abs_path: abs_path.to_path_buf(),
            line,
            col,
        });
        Some(req_id)
    }

    pub fn completion_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        timeout: Duration,
    ) -> Option<Vec<LspCompletionItem>> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::CompletionSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok()
    }

    pub fn hover_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        timeout: Duration,
    ) -> Option<String> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::HoverSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok().flatten()
    }

    pub fn signature_help_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        timeout: Duration,
    ) -> Option<LspSignatureHelp> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::SignatureHelpSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok().flatten()
    }

    pub fn definition_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        timeout: Duration,
    ) -> Option<Vec<LspLocation>> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::DefinitionSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok()
    }

    pub fn type_definition_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        timeout: Duration,
    ) -> Option<Vec<LspLocation>> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::TypeDefinitionSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok()
    }

    pub fn implementation_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        timeout: Duration,
    ) -> Option<Vec<LspLocation>> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::ImplementationSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok()
    }

    pub fn references_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        include_decl: bool,
        timeout: Duration,
    ) -> Option<Vec<LspLocation>> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::ReferencesSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            include_decl,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok()
    }

    pub fn document_highlight_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        timeout: Duration,
    ) -> Option<Vec<LspDocumentHighlight>> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::DocumentHighlightSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok()
    }

    pub fn prepare_rename_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        timeout: Duration,
    ) -> Option<LspPrepareRename> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::PrepareRenameSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok().flatten()
    }

    pub fn rename_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        line: u32,
        col: u32,
        new_name: &str,
        timeout: Duration,
    ) -> Option<LspWorkspaceEdit> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::RenameSync {
            abs_path: abs_path.to_path_buf(),
            line,
            col,
            new_name: new_name.to_string(),
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok().flatten()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn code_actions_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        start_line: u32,
        start_col: u32,
        end_line: u32,
        end_col: u32,
        timeout: Duration,
    ) -> Option<Vec<LspCodeAction>> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::CodeActionsSync {
            abs_path: abs_path.to_path_buf(),
            start_line,
            start_col,
            end_line,
            end_col,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok()
    }

    /// Returns the edits that format the file (an empty list: it needs none), or `None` when no
    /// server could format it: none is running, it answered with an error or not in time.
    pub fn formatting_sync(
        &self,
        abs_path: &Path,
        language_id: &str,
        tab_size: usize,
        insert_spaces: bool,
        timeout: Duration,
    ) -> Option<Vec<LspTextEdit>> {
        let tx = self.primary_server_tx(language_id)?;
        let (rtx, rrx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::FormattingSync {
            abs_path: abs_path.to_path_buf(),
            tab_size,
            insert_spaces,
            reply: rtx,
        })
        .ok()?;
        rrx.recv_timeout(timeout).ok().flatten()
    }

    /// Drains all pending asynchronous LSP events and updates internal server statuses.
    pub fn poll_events(&mut self) -> Vec<LspEvent> {
        let mut events = Vec::new();
        let mut crashed: Vec<String> = Vec::new();
        while let Ok((worker, ev)) = self.ev_rx.try_recv() {
            // A worker that was replaced (Restart Language Servers, or a restart after it
            // failed) may still be finishing: what it reports is about a server that is gone.
            if !self.servers.values().any(|srv| srv.worker == worker) {
                continue;
            }
            if let LspEvent::StatusChanged(ref st) = ev {
                self.statuses.insert(st.id.clone(), st.clone());
                if st.state == ServerState::Failed && self.servers.remove(&st.id).is_some() {
                    crashed.push(st.language_id.clone());
                    let n = self.restarts.entry(st.id.clone()).or_insert(0);
                    *n += 1;
                    if *n <= MAX_AUTO_RESTARTS {
                        // Allow `ensure_language_started` to spawn it again.
                        self.statuses.remove(&st.id);
                    }
                }
            }
            events.push(ev);
        }
        for lang in crashed {
            self.ensure_language_started(&lang);
        }
        events
    }

    pub fn statuses(&self) -> Vec<ServerStatus> {
        self.statuses.values().cloned().collect()
    }

    pub fn active_status_for(&self, language_id: &str) -> Option<&ServerStatus> {
        self.statuses
            .values()
            .find(|s| {
                s.language_id.eq_ignore_ascii_case(language_id) && s.state == ServerState::Ready
            })
            .or_else(|| {
                self.statuses
                    .values()
                    .find(|s| s.language_id.eq_ignore_ascii_case(language_id))
            })
    }

    /// Restarts every server (Restart Language Servers) with a new budget of automatic
    /// restarts, also servers that used theirs up and stayed `Failed`.
    pub fn restart_all(&mut self) {
        for (_, srv) in self.servers.drain() {
            let _ = srv.tx.send(WorkerCmd::Shutdown);
        }
        self.statuses.clear();
        self.restarts.clear();
        let langs: Vec<String> = self
            .opened_docs
            .values()
            .map(|(l, _, _)| l.clone())
            .collect();
        for l in langs {
            self.ensure_language_started(&l);
        }
    }
}

impl Drop for LspManager {
    fn drop(&mut self) {
        for (_, srv) in self.servers.drain() {
            let _ = srv.tx.send(WorkerCmd::Shutdown);
        }
    }
}

fn flush_diagnostics(client: &mut LspClient, server_id: &str, ev_tx: &WorkerEvents) {
    let published = client.take_diagnostics();
    if !published.is_empty() {
        ev_tx.send(LspEvent::Diagnostics {
            server_id: server_id.to_string(),
            published,
        });
    }
}

/// Events of one worker for the manager, tagged with the worker's number.
struct WorkerEvents {
    worker: u64,
    tx: Sender<(u64, LspEvent)>,
}

impl WorkerEvents {
    /// Sends `ev`; once the manager is gone nobody needs it.
    fn send(&self, ev: LspEvent) {
        let _ = self.tx.send((self.worker, ev));
    }
}

/// Channels of one server worker: its command queue, a sender into that queue (used to wake
/// the worker when the server pushes diagnostics), and the event stream back to the manager.
struct WorkerChannels {
    cmd_rx: Receiver<WorkerCmd>,
    wake_tx: Sender<WorkerCmd>,
    ev_tx: WorkerEvents,
}

fn run_worker(
    workspace_root: PathBuf,
    spec: LspServerSpec,
    language_id: String,
    isolated_cache: bool,
    initial_docs: Vec<(PathBuf, String, i64, String)>,
    channels: WorkerChannels,
) {
    let WorkerChannels {
        cmd_rx,
        wake_tx,
        ev_tx,
    } = channels;
    let mut client = match LspClient::start_server(&workspace_root, &spec, isolated_cache) {
        Ok(c) => c,
        Err(err) => {
            ev_tx.send(LspEvent::StatusChanged(ServerStatus {
                id: spec.id.clone(),
                display_name: spec.display_name.clone(),
                language_id,
                state: ServerState::Failed,
                version: None,
                detail: err.to_string(),
            }));
            return;
        }
    };

    ev_tx.send(LspEvent::StatusChanged(ServerStatus {
        id: spec.id.clone(),
        display_name: spec.display_name.clone(),
        language_id: language_id.clone(),
        state: ServerState::Ready,
        version: client.server_version.clone(),
        detail: "Ready".into(),
    }));

    for (abs_path, lang, ver, text) in initial_docs {
        let _ = client.did_open_text(&abs_path, &lang, ver, &text);
    }
    // Diagnostics arrive whenever the server finishes analysing, not only in reply to our
    // requests: wake this worker to publish them right away.
    client.set_diagnostics_hook(Box::new(move || {
        let _ = wake_tx.send(WorkerCmd::FlushDiagnostics);
    }));

    let failure = loop {
        let Ok(cmd) = cmd_rx.recv() else {
            return;
        };
        if !client.is_alive() {
            break "server exited unexpectedly";
        }
        match cmd {
            WorkerCmd::FlushDiagnostics => {
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::DidOpen {
                abs_path,
                language_id: lang,
                version,
                text,
            } => {
                let _ = client.did_open_text(&abs_path, &lang, version, &text);
            }
            WorkerCmd::DidChange {
                abs_path,
                version,
                text,
            } => {
                let _ = client.did_change(&abs_path, version, &text);
            }
            WorkerCmd::DidSave { abs_path } => {
                let _ = client.did_save(&abs_path);
            }
            WorkerCmd::DidClose { abs_path } => {
                let _ = client.did_close(&abs_path);
            }
            WorkerCmd::DidChangeWatchedFiles { changes } => {
                let _ = client.did_change_watched_files(&changes);
            }
            WorkerCmd::CompletionAsync {
                request_id,
                rel_path,
                abs_path,
                line,
                col,
            } => {
                if let Ok(items) = client.completion(&abs_path, line, col) {
                    ev_tx.send(LspEvent::Completion {
                        request_id,
                        rel_path,
                        items,
                    });
                }
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::CompletionSync {
                abs_path,
                line,
                col,
                reply,
            } => {
                let items = client.completion(&abs_path, line, col).unwrap_or_default();
                let _ = reply.send(items);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::HoverAsync {
                request_id,
                rel_path,
                abs_path,
                line,
                col,
            } => {
                let markdown = client.hover(&abs_path, line, col).ok().flatten();
                ev_tx.send(LspEvent::Hover {
                    request_id,
                    rel_path,
                    markdown,
                });
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::HoverSync {
                abs_path,
                line,
                col,
                reply,
            } => {
                let md = client.hover(&abs_path, line, col).ok().flatten();
                let _ = reply.send(md);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::SignatureHelpSync {
                abs_path,
                line,
                col,
                reply,
            } => {
                let help = client.signature_help(&abs_path, line, col).ok().flatten();
                let _ = reply.send(help);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::DefinitionSync {
                abs_path,
                line,
                col,
                reply,
            } => {
                let locs = client
                    .goto_definition(&abs_path, line, col)
                    .unwrap_or_default();
                let _ = reply.send(locs);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::TypeDefinitionSync {
                abs_path,
                line,
                col,
                reply,
            } => {
                let locs = client
                    .goto_type_definition(&abs_path, line, col)
                    .unwrap_or_default();
                let _ = reply.send(locs);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::ImplementationSync {
                abs_path,
                line,
                col,
                reply,
            } => {
                let locs = client
                    .goto_implementation(&abs_path, line, col)
                    .unwrap_or_default();
                let _ = reply.send(locs);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::ReferencesSync {
                abs_path,
                line,
                col,
                include_decl,
                reply,
            } => {
                let locs = client
                    .references(&abs_path, line, col, include_decl)
                    .unwrap_or_default();
                let _ = reply.send(locs);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::DocumentHighlightSync {
                abs_path,
                line,
                col,
                reply,
            } => {
                let hl = client
                    .document_highlight(&abs_path, line, col)
                    .unwrap_or_default();
                let _ = reply.send(hl);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::PrepareRenameSync {
                abs_path,
                line,
                col,
                reply,
            } => {
                let prep = client.prepare_rename(&abs_path, line, col).ok().flatten();
                let _ = reply.send(prep);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::RenameSync {
                abs_path,
                line,
                col,
                new_name,
                reply,
            } => {
                let edit = client
                    .rename_workspace(&abs_path, line, col, &new_name)
                    .ok();
                let _ = reply.send(edit);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::CodeActionsSync {
                abs_path,
                start_line,
                start_col,
                end_line,
                end_col,
                reply,
            } => {
                let actions = client
                    .code_actions_range(&abs_path, start_line, start_col, end_line, end_col)
                    .unwrap_or_default();
                let _ = reply.send(actions);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::FormattingSync {
                abs_path,
                tab_size,
                insert_spaces,
                reply,
            } => {
                let edits = client.formatting(&abs_path, tab_size, insert_spaces).ok();
                let _ = reply.send(edits);
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::InlayHintsAsync {
                rel_path,
                abs_path,
                start_line,
                end_line,
            } => {
                if let Ok(hints) = client.inlay_hints(&abs_path, start_line, end_line) {
                    ev_tx.send(LspEvent::InlayHints { rel_path, hints });
                }
                flush_diagnostics(&mut client, &spec.id, &ev_tx);
            }
            WorkerCmd::Shutdown => {
                let _ = client.shutdown();
                return;
            }
        }
        if !client.is_alive() {
            break "server exited unexpectedly";
        }
        // A hung server is treated like a crashed one.
        if !client.is_responsive() {
            break "server stopped responding";
        }
    };
    // Stop the server and everything it started before the manager starts a replacement
    // (within its restart budget): some servers lock their workspace data.
    let version = client.server_version.clone();
    drop(client);
    ev_tx.send(LspEvent::StatusChanged(ServerStatus {
        id: spec.id.clone(),
        display_name: spec.display_name.clone(),
        language_id,
        state: ServerState::Failed,
        version,
        detail: failure.into(),
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(detail: &str) -> LspEvent {
        LspEvent::StatusChanged(ServerStatus {
            id: "fake".into(),
            display_name: "fake".into(),
            language_id: "fake".into(),
            state: ServerState::Failed,
            version: None,
            detail: detail.into(),
        })
    }

    /// Registers worker `worker` as the running "fake" server, as `spawn_worker` would, and
    /// returns what the manager sends that worker.
    fn run_fake_server(mgr: &mut LspManager, worker: u64) -> mpsc::Receiver<WorkerCmd> {
        let spec = LspServerSpec {
            id: "fake".into(),
            display_name: "fake".into(),
            binary: "glcode-no-such-server".into(),
            args: Vec::new(),
            languages: vec!["fake".into()],
            priority: 1,
            license: String::new(),
            sha256_checksum: None,
        };
        let (tx, rx) = mpsc::channel();
        mgr.servers.insert(
            "fake".into(),
            RunningServer {
                spec,
                worker,
                tx,
                _handle: thread::spawn(|| {}),
            },
        );
        rx
    }

    #[test]
    fn a_change_to_a_document_the_servers_do_not_have_opens_it() {
        let mut mgr = LspManager::new(std::env::temp_dir(), "phpactor".into(), true);
        let commands = run_fake_server(&mut mgr, 1);
        let doc = std::env::temp_dir().join("renamed.fake");

        mgr.notify_change(&doc, "fake", "a");
        mgr.notify_change(&doc, "fake", "ab");
        mgr.notify_close(&doc, "fake");
        let sent: Vec<String> = commands
            .try_iter()
            .map(|cmd| match cmd {
                WorkerCmd::DidOpen { version, text, .. } => format!("open v{version} {text}"),
                WorkerCmd::DidChange { version, text, .. } => format!("change v{version} {text}"),
                WorkerCmd::DidClose { .. } => "close".into(),
                _ => "other".into(),
            })
            .collect();
        assert_eq!(sent, ["open v1 a", "change v2 ab", "close"]);
    }

    #[test]
    fn events_of_a_replaced_worker_are_ignored() {
        let mut mgr = LspManager::new(std::env::temp_dir(), "phpactor".into(), true);
        run_fake_server(&mut mgr, 2);

        // Worker 1 was replaced by worker 2 (Restart Language Servers) and reports only now.
        mgr.ev_tx
            .send((1, failed("server stopped responding")))
            .unwrap();
        assert!(mgr.poll_events().is_empty());
        assert!(mgr.servers.contains_key("fake"));
        assert!(mgr.statuses().is_empty());
        assert!(mgr.restarts.is_empty());

        // The current worker's failure still restarts the server.
        mgr.ev_tx
            .send((2, failed("server stopped responding")))
            .unwrap();
        assert_eq!(mgr.poll_events().len(), 1);
        assert!(!mgr.servers.contains_key("fake"));
        assert_eq!(mgr.restarts.get("fake"), Some(&1));
    }

    #[test]
    fn restart_all_gives_a_new_budget_of_automatic_restarts() {
        /// Crashes the server run by `worker`. A crash within the budget clears the status, so
        /// the server is started again; once the budget is used up it stays `Failed`.
        fn crash(mgr: &mut LspManager, worker: u64) -> Option<ServerState> {
            run_fake_server(mgr, worker);
            mgr.ev_tx
                .send((worker, failed("server exited unexpectedly")))
                .unwrap();
            mgr.poll_events();
            mgr.statuses().first().map(|s| s.state)
        }

        let mut mgr = LspManager::new(std::env::temp_dir(), "phpactor".into(), true);
        let budget = u64::from(MAX_AUTO_RESTARTS);
        for worker in 1..=budget {
            assert_eq!(crash(&mut mgr, worker), None, "crash {worker} is restarted");
        }
        assert_eq!(crash(&mut mgr, budget + 1), Some(ServerState::Failed));

        mgr.restart_all();
        assert_eq!(
            crash(&mut mgr, budget + 2),
            None,
            "restarted after a manual restart"
        );
        assert_eq!(mgr.restarts.get("fake"), Some(&1));
    }
}
