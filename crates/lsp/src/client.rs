//! Live LSP JSON-RPC 2.0 client over stdio for `gopls`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use glcode_common::paths::{canonicalize_plain, verbatim_to_plain};
use serde::{Deserialize, Serialize};

use crate::json::{parse_json, JsonValue};
use crate::registry::LspServerSpec;

/// Resolved LSP source location: 1-based line and character column for editor display (the
/// client converts the server's UTF-16 columns).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspLocation {
    pub uri: String,
    pub path: Option<PathBuf>,
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

/// Workspace symbol returned by `workspace/symbol`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspSymbolInfo {
    pub name: String,
    pub kind: i64,
    pub container: Option<String>,
    pub location: LspLocation,
}

/// Completion item returned by `textDocument/completion` (LSP 3.17).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspCompletionItem {
    pub label: String,
    pub detail: Option<String>,
    pub documentation: Option<String>,
    pub kind: i64,
    pub insert_text: Option<String>,
    pub sort_text: Option<String>,
    pub filter_text: Option<String>,
    pub text_edit: Option<LspTextEdit>,
    #[serde(default)]
    pub additional_text_edits: Vec<LspTextEdit>,
}

/// Diagnostic published via `textDocument/publishDiagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspDiagnostic {
    pub uri: String,
    pub line: u32,
    pub column: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub severity: i64,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
}

/// Text edit inside an LSP `WorkspaceEdit` (Rename / CodeAction / Formatting).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspTextEdit {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub new_text: String,
}

/// Multi-file edits returned by Rename / CodeAction (supports both `changes` and `documentChanges`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspWorkspaceEdit {
    pub changes: BTreeMap<String, Vec<LspTextEdit>>,
}

impl LspWorkspaceEdit {
    pub fn is_empty(&self) -> bool {
        self.changes.values().all(Vec::is_empty)
    }
}

/// Code action returned by `textDocument/codeAction` (Extract / Inline / Optimize Imports / Quick Fix).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspCodeAction {
    pub title: String,
    pub kind: Option<String>,
    pub is_preferred: bool,
    pub edit: Option<LspWorkspaceEdit>,
    pub command: Option<String>,
}

/// Signature help returned by `textDocument/signatureHelp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspParameterInfo {
    pub label: String,
    pub documentation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspSignatureInfo {
    pub label: String,
    pub documentation: Option<String>,
    pub parameters: Vec<LspParameterInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspSignatureHelp {
    pub signatures: Vec<LspSignatureInfo>,
    pub active_signature: usize,
    pub active_parameter: usize,
}

/// Range and placeholder returned by `textDocument/prepareRename`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspPrepareRename {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
    pub placeholder: Option<String>,
}

/// Highlight occurrence returned by `textDocument/documentHighlight`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspDocumentHighlight {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
    /// 1 = Text, 2 = Read, 3 = Write.
    pub kind: i64,
}

/// Inlay hint returned by `textDocument/inlayHint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspInlayHint {
    pub line: u32,
    pub column: u32,
    pub label: String,
    /// 1 = Type, 2 = Parameter.
    pub kind: i64,
}

/// What happened to a file on disk (LSP `FileChangeType`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChangeKind {
    Created,
    Changed,
    Deleted,
}

impl FileChangeKind {
    /// The `FileChangeType` sent to the server.
    fn lsp_type(self) -> f64 {
        match self {
            Self::Created => 1.0,
            Self::Changed => 2.0,
            Self::Deleted => 3.0,
        }
    }

    /// The `WatchKind` bit a watcher needs to receive this change.
    fn watch_kind_bit(self) -> i64 {
        match self {
            Self::Created => 1,
            Self::Changed => 2,
            Self::Deleted => 4,
        }
    }
}

/// A file that changed on disk without going through the editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchedFileChange {
    /// Absolute path.
    pub path: PathBuf,
    pub kind: FileChangeKind,
    /// LSP language id of the file (`""` if none): a server that registered no file watchers
    /// gets the changes of its own languages.
    pub language_id: String,
}

/// A `FileSystemWatcher` registered by the server for `workspace/didChangeWatchedFiles`.
struct FileWatcher {
    /// Directory of a relative pattern: the glob is matched against the path below it.
    /// `None` for a plain pattern, which is matched against the absolute path, as VS Code does.
    base: Option<PathBuf>,
    glob: globset::GlobMatcher,
    /// `WatchKind` bits: Create = 1, Change = 2, Delete = 4.
    kind: i64,
}

impl FileWatcher {
    fn matches(&self, change: &WatchedFileChange) -> bool {
        if self.kind & change.kind.watch_kind_bit() == 0 {
            return false;
        }
        // Servers know the plain form of a Windows path only.
        let plain = change.path.to_str().and_then(verbatim_to_plain);
        let path = plain.as_deref().map_or(change.path.as_path(), Path::new);
        match &self.base {
            Some(base) => path
                .strip_prefix(base)
                .is_ok_and(|rel| self.glob.is_match(rel)),
            None => self.glob.is_match(path),
        }
    }
}

const DID_CHANGE_WATCHED_FILES: &str = "workspace/didChangeWatchedFiles";

/// Servers that watch their files themselves, more completely than GLCode's workspace watcher
/// (which skips gitignored files and everything outside the project). Offering them
/// `didChangeWatchedFiles` registration would make them stop.
const SELF_WATCHING_SERVERS: &[&str] = &["rust-analyzer"];

/// Parses the watchers of a `workspace/didChangeWatchedFiles` registration: plain glob
/// patterns (`**/*.go`) and relative patterns (`{ baseUri, pattern }`, whose base is a URI or a
/// workspace folder).
fn parse_file_watchers(register_options: &JsonValue) -> Vec<FileWatcher> {
    let watchers = register_options
        .get("watchers")
        .and_then(JsonValue::as_array)
        .unwrap_or_default();
    watchers
        .iter()
        .filter_map(|w| {
            let glob_pattern = w.get("globPattern")?;
            let (base, pattern) = match glob_pattern.as_str() {
                Some(pattern) => (None, pattern),
                None => {
                    let base_uri = glob_pattern.get("baseUri")?;
                    let base_uri = base_uri
                        .as_str()
                        .or_else(|| base_uri.get("uri")?.as_str())?;
                    let pattern = glob_pattern.get("pattern")?.as_str()?;
                    (Some(file_uri_to_path(base_uri)?), pattern)
                }
            };
            let glob = globset::GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .ok()?
                .compile_matcher();
            let kind = w.get("kind").and_then(JsonValue::as_i64).unwrap_or(7);
            Some(FileWatcher { base, glob, kind })
        })
        .collect()
}

/// Options for spawning `gopls`.
#[derive(Debug, Clone)]
pub struct LspLaunchConfig {
    pub binary: String,
    /// When true, isolates Go/gopls caches inside the system temp dir (safe for sandboxes/CI).
    pub isolated_cache: bool,
}

impl Default for LspLaunchConfig {
    fn default() -> Self {
        Self {
            binary: "gopls".to_string(),
            isolated_cache: true,
        }
    }
}

/// Framed JSON-RPC 2.0 LSP 3.17+ client bound to any LSP server process.
///
/// A dedicated reader thread consumes the server's stdout continuously: responses are routed
/// to the waiting request by id, `publishDiagnostics` is stored as it arrives (and a hook can
/// wake the owner), and server-to-client requests are answered. A writer thread sends the
/// client's messages, so a server that stops reading never blocks its owner. Requests time out
/// (and are cancelled with `$/cancelRequest`) instead of blocking forever; a crashed server is
/// detected through [`LspClient::is_alive`] and a hung one through [`LspClient::is_responsive`].
pub struct LspClient {
    child: Child,
    shared: Arc<ClientShared>,
    next_id: i64,
    workspace_root: PathBuf,
    /// Language ids of the server's spec; the first one is the default for `didOpen`.
    languages: Vec<String>,
    /// The server is not offered file watching ([`SELF_WATCHING_SERVERS`]).
    watches_files_itself: bool,
    request_timeout: Duration,
    /// Requests in a row that timed out while the server sent nothing at all.
    silent_timeouts: u32,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
}

/// Default time a request may take before it is cancelled.
pub const LSP_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Requests in a row that may time out while the server stays silent before it counts as hung
/// (frozen, deadlocked or stuck in a loop). A server that is only busy still answers cancelled
/// requests late or sends notifications in the meantime.
const MAX_SILENT_TIMEOUTS: u32 = 3;
/// How long a stopped server may take to exit after `SIGTERM` before its process group is killed.
const SERVER_STOP_GRACE: Duration = Duration::from_millis(500);
/// Input a server may leave unread before it counts as hung: about 1,300 full-text changes of a
/// 100 KB file. Caps memory for servers that only get notifications (`ruff`, `tailwindcss`)
/// and so never time out.
const MAX_QUEUED_BYTES: usize = 128 * 1024 * 1024;
/// Largest message accepted from a server (a corrupt `Content-Length` must not allocate GiBs).
const MAX_LSP_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// Files larger than this keep the server's columns in locations instead of being read from
/// disk to convert them: GLCode opens such files as a read-only preview, and a minified
/// bundle can be one line of that size.
const MAX_LOCATION_FILE_BYTES: u64 = 10 * 1024 * 1024;

type PendingReply = mpsc::Sender<Result<JsonValue, String>>;

/// State shared between the client and its reader thread.
struct ClientShared {
    /// Framed messages for the writer thread ([`write_loop`]); `None` once the client is
    /// dropped, which closes the server's input after the queued messages.
    outgoing: Mutex<Option<mpsc::Sender<String>>>,
    /// Bytes queued for the writer thread and not yet written.
    queued_bytes: Arc<AtomicUsize>,
    /// The server left more than [`MAX_QUEUED_BYTES`] of its input unread.
    input_stalled: AtomicBool,
    pending: Mutex<HashMap<i64, PendingReply>>,
    alive: AtomicBool,
    /// Messages received from the server so far.
    received: AtomicU64,
    /// Latest `publishDiagnostics` per document URI.
    diagnostics: Mutex<BTreeMap<String, Vec<LspDiagnostic>>>,
    /// URIs whose diagnostics changed since the last [`LspClient::take_diagnostics`] — including
    /// URIs that were cleared with an empty list.
    changed_diagnostics: Mutex<BTreeSet<String>>,
    /// Text of documents opened/changed through this client, keyed by URI. Needed to convert
    /// between the editor's character columns and LSP's UTF-16 code-unit columns.
    doc_texts: Mutex<HashMap<String, String>>,
    /// Called (on the reader thread) whenever diagnostics changed.
    on_diagnostics: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Diagnostics exactly as the server sent them, per URI: `codeAction` requests must pass
    /// them back in `context.diagnostics` for servers to offer quick fixes.
    raw_diagnostics: Mutex<HashMap<String, Vec<JsonValue>>>,
    /// File watchers the server registered, by registration id.
    file_watchers: Mutex<HashMap<String, Vec<FileWatcher>>>,
}

impl ClientShared {
    fn new(outgoing: mpsc::Sender<String>, queued_bytes: Arc<AtomicUsize>) -> Self {
        Self {
            outgoing: Mutex::new(Some(outgoing)),
            queued_bytes,
            input_stalled: AtomicBool::new(false),
            pending: Mutex::new(HashMap::new()),
            alive: AtomicBool::new(true),
            received: AtomicU64::new(0),
            diagnostics: Mutex::new(BTreeMap::new()),
            changed_diagnostics: Mutex::new(BTreeSet::new()),
            doc_texts: Mutex::new(HashMap::new()),
            on_diagnostics: Mutex::new(None),
            raw_diagnostics: Mutex::new(HashMap::new()),
            file_watchers: Mutex::new(HashMap::new()),
        }
    }

    /// Queues `msg` for the writer thread; fails once the server's input is closed or the
    /// server stopped reading it.
    fn send(&self, msg: &JsonValue) -> io::Result<()> {
        if self.queued_bytes.load(Ordering::SeqCst) > MAX_QUEUED_BYTES {
            self.input_stalled.store(true, Ordering::SeqCst);
            return Err(io::Error::other("LSP server stopped reading its input"));
        }
        let payload = msg.to_json_string();
        let frame = format!("Content-Length: {}\r\n\r\n{payload}", payload.len());
        self.queued_bytes.fetch_add(frame.len(), Ordering::SeqCst);
        let outgoing = self.outgoing.lock().unwrap_or_else(|e| e.into_inner());
        // The writer thread only stops when writing to the server failed.
        let sent = outgoing.as_ref().is_some_and(|tx| tx.send(frame).is_ok());
        if !sent {
            self.alive.store(false, Ordering::SeqCst);
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "LSP server input closed",
            ));
        }
        Ok(())
    }

    fn utf16_col_to_char(&self, uri: &str, line0: u32, utf16_col0: u32) -> u32 {
        let texts = self.doc_texts.lock().unwrap_or_else(|e| e.into_inner());
        match texts.get(uri).and_then(|t| nth_line(t, line0 as usize)) {
            Some(line) => utf16_to_char_col(line, utf16_col0 as usize) as u32,
            None => utf16_col0,
        }
    }

    /// Converts the UTF-16 columns of `locations`, as [`parse_single_location`] leaves them,
    /// into character columns. It uses the text the server sees: the open document, or the
    /// file on disk for a document this client has not opened (a definition in another
    /// package, most references). A column whose line cannot be read stays as it is.
    fn locations_to_char_cols<'a>(&self, locations: impl IntoIterator<Item = &'a mut LspLocation>) {
        let mut by_file: HashMap<String, Vec<&mut LspLocation>> = HashMap::new();
        for loc in locations {
            // Documents are keyed by our spelling of the URI, as in diagnostics.
            let key = loc
                .path
                .as_deref()
                .map_or_else(|| loc.uri.clone(), path_to_file_uri);
            by_file.entry(key).or_default().push(loc);
        }
        for (uri, locs) in by_file {
            let wanted: BTreeSet<u32> = locs
                .iter()
                .flat_map(|l| [l.start_line, l.end_line])
                .collect();
            let lines = self.lines_seen_by_server(&uri, locs[0].path.as_deref(), &wanted);
            let to_char = |line: u32, col: u32| match lines.get(&line) {
                Some(text) => utf16_to_char_col(text, col.saturating_sub(1) as usize) as u32 + 1,
                None => col,
            };
            for loc in locs {
                loc.start_col = to_char(loc.start_line, loc.start_col);
                loc.end_col = to_char(loc.end_line, loc.end_col);
            }
        }
    }

    /// The 1-based lines `wanted` of `uri`: from the open document, otherwise from `path` on
    /// disk (up to [`MAX_LOCATION_FILE_BYTES`]), read once up to the last wanted line.
    fn lines_seen_by_server(
        &self,
        uri: &str,
        path: Option<&Path>,
        wanted: &BTreeSet<u32>,
    ) -> HashMap<u32, String> {
        let Some(&last) = wanted.last() else {
            return HashMap::new();
        };
        let texts = self.doc_texts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(text) = texts.get(uri) {
            return (1..=last)
                .zip(text.split('\n'))
                .filter(|(n, _)| wanted.contains(n))
                .map(|(n, line)| (n, line.strip_suffix('\r').unwrap_or(line).to_string()))
                .collect();
        }
        drop(texts);
        let Some(file) = path.and_then(|p| fs::File::open(p).ok()).filter(|f| {
            f.metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_LOCATION_FILE_BYTES)
        }) else {
            return HashMap::new();
        };
        let mut reader = BufReader::new(file);
        let mut lines = HashMap::new();
        let mut buf = Vec::new();
        for n in 1..=last {
            buf.clear();
            if reader.read_until(b'\n', &mut buf).unwrap_or(0) == 0 {
                break;
            }
            if wanted.contains(&n) {
                let line = String::from_utf8_lossy(&buf);
                lines.insert(n, line.trim_end_matches(['\n', '\r']).to_string());
            }
        }
        lines
    }

    /// Reader thread: routes every message from the server until it closes stdout.
    fn read_loop(self: Arc<Self>, mut stdout: BufReader<ChildStdout>) {
        while let Ok(incoming) = read_lsp_message(&mut stdout) {
            self.received.fetch_add(1, Ordering::SeqCst);
            let id = incoming.get("id").cloned();
            let method = incoming
                .get("method")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            match (id, method) {
                // Response to one of our requests.
                (Some(id), None) => {
                    let Some(id) = id.as_i64() else { continue };
                    let waiter = self
                        .pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id);
                    if let Some(tx) = waiter {
                        let reply = match incoming.get("error") {
                            Some(err) => Err(err.to_json_string()),
                            None => Ok(incoming.get("result").cloned().unwrap_or(JsonValue::Null)),
                        };
                        let _ = tx.send(reply);
                    }
                }
                // Server-to-client request: answer with a result of the expected shape (ids
                // may be numbers or strings and are echoed back unchanged).
                (Some(id), Some(method)) => {
                    let result = match method.as_str() {
                        "workspace/configuration" => {
                            let n = incoming
                                .get("params")
                                .and_then(|p| p.get("items"))
                                .and_then(|i| i.as_array())
                                .map_or(0, |a| a.len());
                            JsonValue::Array(vec![JsonValue::Null; n])
                        }
                        "workspace/applyEdit" => {
                            JsonValue::obj([("applied", JsonValue::Bool(false))])
                        }
                        "client/registerCapability" => {
                            self.register_file_watchers(incoming.get("params"));
                            JsonValue::Null
                        }
                        "client/unregisterCapability" => {
                            self.unregister_file_watchers(incoming.get("params"));
                            JsonValue::Null
                        }
                        "workspace/workspaceFolders" => JsonValue::Null,
                        _ => JsonValue::Null,
                    };
                    let _ = self.send(&JsonValue::obj([
                        ("jsonrpc", JsonValue::String("2.0".into())),
                        ("id", id),
                        ("result", result),
                    ]));
                }
                (None, Some(method)) if method == "textDocument/publishDiagnostics" => {
                    if let Some(params) = incoming.get("params") {
                        self.record_published_diagnostics(params);
                        if let Some(hook) = self
                            .on_diagnostics
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .as_ref()
                        {
                            hook();
                        }
                    }
                }
                _ => {}
            }
        }
        // EOF or a broken stream: the server is gone. Fail every waiting request now.
        self.alive.store(false, Ordering::SeqCst);
        for (_, tx) in self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
        {
            let _ = tx.send(Err("LSP server exited".into()));
        }
        // Wake the owner so an idle client notices the crash.
        if let Some(hook) = self
            .on_diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            hook();
        }
    }

    /// Keeps the file watchers of a `client/registerCapability` request (other dynamic
    /// registrations are acknowledged but ignored).
    fn register_file_watchers(&self, params: Option<&JsonValue>) {
        let registrations = params
            .and_then(|p| p.get("registrations"))
            .and_then(JsonValue::as_array)
            .unwrap_or_default();
        let mut file_watchers = self.file_watchers.lock().unwrap_or_else(|e| e.into_inner());
        for reg in registrations {
            if reg.get("method").and_then(JsonValue::as_str) != Some(DID_CHANGE_WATCHED_FILES) {
                continue;
            }
            let Some(id) = reg.get("id").and_then(JsonValue::as_str) else {
                continue;
            };
            let watchers = reg
                .get("registerOptions")
                .map(parse_file_watchers)
                .unwrap_or_default();
            if !watchers.is_empty() {
                file_watchers.insert(id.to_string(), watchers);
            }
        }
    }

    fn unregister_file_watchers(&self, params: Option<&JsonValue>) {
        // The protocol spells this field `unregisterations`.
        let unregistrations = params
            .and_then(|p| p.get("unregisterations"))
            .and_then(JsonValue::as_array)
            .unwrap_or_default();
        let mut file_watchers = self.file_watchers.lock().unwrap_or_else(|e| e.into_inner());
        for unreg in unregistrations {
            if let Some(id) = unreg.get("id").and_then(JsonValue::as_str) {
                file_watchers.remove(id);
            }
        }
    }

    /// Stores one `publishDiagnostics` notification: it replaces the whole set for its URI
    /// (an empty array clears it). Columns are converted from UTF-16 to characters.
    fn record_published_diagnostics(&self, params: &JsonValue) {
        let uri = params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
        // Servers may spell a URI in their own way (`c%3A` for `C:`, `a+b` for `a%2Bb`);
        // documents are looked up by our spelling.
        let uri = file_uri_to_path(uri).map_or_else(|| uri.to_string(), |p| path_to_file_uri(&p));
        let Some(arr) = params.get("diagnostics").and_then(|v| v.as_array()) else {
            return;
        };
        self.raw_diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uri.clone(), arr.to_vec());
        let pos = |d: &JsonValue, which: &str| -> Option<(u32, u32)> {
            let p = d.get("range")?.get(which)?;
            Some((
                p.get("line")?.as_i64()?.max(0) as u32,
                p.get("character")?.as_i64()?.max(0) as u32,
            ))
        };
        let mut list = Vec::with_capacity(arr.len());
        for d in arr {
            let (l0, c16) = pos(d, "start").unwrap_or((0, 0));
            let (el0, ec16) = pos(d, "end").unwrap_or((l0, c16));
            let code = d.get("code").and_then(|c| match c {
                JsonValue::String(s) => Some(s.clone()),
                JsonValue::Number(n) => Some(format!("{}", *n as i64)),
                _ => None,
            });
            list.push(LspDiagnostic {
                uri: uri.clone(),
                line: l0 + 1,
                column: self.utf16_col_to_char(&uri, l0, c16) + 1,
                end_line: el0 + 1,
                end_col: self.utf16_col_to_char(&uri, el0, ec16) + 1,
                severity: d.get("severity").and_then(|v| v.as_i64()).unwrap_or(1),
                message: d
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                source: d.get("source").and_then(|v| v.as_str()).map(String::from),
                code,
            });
        }
        {
            let mut diags = self.diagnostics.lock().unwrap_or_else(|e| e.into_inner());
            if list.is_empty() {
                diags.remove(&uri);
            } else {
                diags.insert(uri.clone(), list);
            }
        }
        self.changed_diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uri);
    }
}

/// Writer thread: sends queued messages until the queue closes or the server's input breaks.
/// Writes to a server that stopped reading block here once the pipe is full, never the owner.
fn write_loop(mut stdin: ChildStdin, outgoing: mpsc::Receiver<String>, queued: Arc<AtomicUsize>) {
    for msg in outgoing {
        if stdin
            .write_all(msg.as_bytes())
            .and_then(|()| stdin.flush())
            .is_err()
        {
            break;
        }
        queued.fetch_sub(msg.len(), Ordering::SeqCst);
    }
}

/// Reads one `Content-Length`-framed message.
fn read_lsp_message(stdout: &mut BufReader<ChildStdout>) -> io::Result<JsonValue> {
    let mut content_length: Option<usize> = None;
    let mut header_line = String::new();
    loop {
        header_line.clear();
        if stdout.read_line(&mut header_line)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "LSP server closed stdout",
            ));
        }
        let trimmed = header_line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
        }
    }
    let len = content_length
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing LSP Content-Length"))?;
    if len > MAX_LSP_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("LSP message of {len} bytes exceeds the limit"),
        ));
    }
    let mut body = vec![0u8; len];
    stdout.read_exact(&mut body)?;
    let text =
        String::from_utf8(body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    parse_json(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
}

/// Diagnostics for one document, as replaced by a single `publishDiagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedDiagnostics {
    pub uri: String,
    pub diagnostics: Vec<LspDiagnostic>,
}

/// Resolves an LSP server executable on `PATH` or common user toolchain directories.
pub fn resolve_server_binary(binary: &str) -> Option<PathBuf> {
    // Toolchain directories that are often missing from a desktop session's PATH.
    let mut extra = Vec::new();
    if let Some(h) = std::env::var_os("HOME").map(PathBuf::from) {
        extra.extend([
            h.join("go/bin"),
            h.join(".cargo/bin"),
            h.join(".local/bin"),
            h.join(".composer/vendor/bin"),
            h.join(".config/composer/vendor/bin"),
        ]);
    }
    extra.extend([
        PathBuf::from("/usr/local/go/bin"),
        PathBuf::from("/usr/local/bin"),
    ]);
    glcode_common::find_executable(binary, &extra)
}

impl LspClient {
    /// Spawns any LSP server defined by [`LspServerSpec`] (gopls, rust-analyzer, tsserver, phpactor, basedpyright, etc.).
    pub fn start_server(
        workspace_root: &Path,
        spec: &LspServerSpec,
        isolated_cache: bool,
    ) -> io::Result<Self> {
        // Plain, as it is the server's working directory: `cmd.exe`, which runs npm's `.cmd`
        // wrappers, replaces a verbatim one with the Windows directory.
        let canonical = canonicalize_plain(workspace_root)?;
        let exe =
            resolve_server_binary(&spec.binary).unwrap_or_else(|| PathBuf::from(&spec.binary));
        let mut cmd = Command::new(exe);
        cmd.args(&spec.args)
            .current_dir(&canonical)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        if isolated_cache && spec.id == "gopls" {
            let tmp_base = std::env::temp_dir().join("glcode-gopls-cache");
            let gocache = tmp_base.join("go-build");
            let gomod = tmp_base.join("gomod");
            let xdg = tmp_base.join("xdg");
            let _ = fs::create_dir_all(&gocache);
            let _ = fs::create_dir_all(&gomod);
            let _ = fs::create_dir_all(&xdg);
            cmd.env("GOCACHE", &gocache)
                .env("GOMODCACHE", &gomod)
                .env("XDG_CACHE_HOME", &xdg);
        }

        // Its own process group: stopping the server also stops the workers it started
        // (`typescript-language-server` runs `tsserver`).
        let mut child = glcode_common::process::spawn_in_new_group(&mut cmd).spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("failed to capture LSP stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("failed to capture LSP stdout"))?;

        let (outgoing, outgoing_rx) = mpsc::channel();
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let writer_queued = Arc::clone(&queued_bytes);
        std::thread::Builder::new()
            .name(format!("glcode-lsp-write-{}", spec.id))
            .spawn(move || write_loop(stdin, outgoing_rx, writer_queued))?;
        let shared = Arc::new(ClientShared::new(outgoing, queued_bytes));
        let reader_shared = Arc::clone(&shared);
        // Not joined: the reader ends when the server's output closes, but a process that left
        // the group (or any child on Windows, where groups are not used) could keep it open, and
        // stopping a server must never block its worker.
        std::thread::Builder::new()
            .name(format!("glcode-lsp-read-{}", spec.id))
            .spawn(move || reader_shared.read_loop(BufReader::new(stdout)))?;
        let mut client = Self {
            child,
            shared,
            next_id: 1,
            workspace_root: canonical,
            languages: spec.languages.clone(),
            watches_files_itself: SELF_WATCHING_SERVERS.contains(&spec.id.as_str()),
            request_timeout: LSP_REQUEST_TIMEOUT,
            silent_timeouts: 0,
            server_name: None,
            server_version: None,
        };

        client.initialize()?;
        Ok(client)
    }

    /// Spawns `gopls`, runs the `initialize` / `initialized` handshake, and returns a live client.
    pub fn start_gopls(workspace_root: &Path, cfg: &LspLaunchConfig) -> io::Result<Self> {
        let spec = LspServerSpec {
            id: "gopls".into(),
            display_name: "gopls".into(),
            binary: cfg.binary.clone(),
            args: vec!["serve".into()],
            languages: vec!["go".into()],
            priority: 100,
            license: "BSD-3-Clause".into(),
            sha256_checksum: None,
        };
        Self::start_server(workspace_root, &spec, cfg.isolated_cache)
    }

    fn initialize(&mut self) -> io::Result<()> {
        let root_uri = path_to_file_uri(&self.workspace_root);
        let root_name = self
            .workspace_root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("workspace")
            .to_string();

        let mut workspace_capabilities = vec![
            (
                "symbol",
                JsonValue::obj([("dynamicRegistration", JsonValue::Bool(false))]),
            ),
            (
                "workspaceEdit",
                JsonValue::obj([("documentChanges", JsonValue::Bool(true))]),
            ),
        ];
        if !self.watches_files_itself {
            workspace_capabilities.push((
                "didChangeWatchedFiles",
                JsonValue::obj([
                    ("dynamicRegistration", JsonValue::Bool(true)),
                    ("relativePatternSupport", JsonValue::Bool(true)),
                ]),
            ));
        }

        let params = JsonValue::obj([
            ("processId", JsonValue::Number(std::process::id() as f64)),
            (
                "clientInfo",
                JsonValue::obj([
                    ("name", JsonValue::String("GLCode".into())),
                    (
                        "version",
                        JsonValue::String(env!("CARGO_PKG_VERSION").into()),
                    ),
                ]),
            ),
            ("rootUri", JsonValue::String(root_uri.clone())),
            (
                "workspaceFolders",
                JsonValue::Array(vec![JsonValue::obj([
                    ("uri", JsonValue::String(root_uri)),
                    ("name", JsonValue::String(root_name)),
                ])]),
            ),
            (
                "capabilities",
                JsonValue::obj([
                    (
                        "textDocument",
                        JsonValue::obj([
                            (
                                "synchronization",
                                JsonValue::obj([
                                    ("didSave", JsonValue::Bool(true)),
                                    ("willSave", JsonValue::Bool(false)),
                                ]),
                            ),
                            (
                                "definition",
                                JsonValue::obj([("linkSupport", JsonValue::Bool(false))]),
                            ),
                            (
                                "implementation",
                                JsonValue::obj([("linkSupport", JsonValue::Bool(false))]),
                            ),
                            (
                                "typeDefinition",
                                JsonValue::obj([("linkSupport", JsonValue::Bool(false))]),
                            ),
                            (
                                "hover",
                                JsonValue::obj([(
                                    "contentFormat",
                                    JsonValue::Array(vec![
                                        JsonValue::String("markdown".into()),
                                        JsonValue::String("plaintext".into()),
                                    ]),
                                )]),
                            ),
                            (
                                "completion",
                                JsonValue::obj([(
                                    "completionItem",
                                    JsonValue::obj([
                                        ("snippetSupport", JsonValue::Bool(false)),
                                        ("deprecatedSupport", JsonValue::Bool(true)),
                                        (
                                            "documentationFormat",
                                            JsonValue::Array(vec![
                                                JsonValue::String("markdown".into()),
                                                JsonValue::String("plaintext".into()),
                                            ]),
                                        ),
                                    ]),
                                )]),
                            ),
                            (
                                "signatureHelp",
                                JsonValue::obj([(
                                    "signatureInformation",
                                    JsonValue::obj([(
                                        "documentationFormat",
                                        JsonValue::Array(vec![
                                            JsonValue::String("markdown".into()),
                                            JsonValue::String("plaintext".into()),
                                        ]),
                                    )]),
                                )]),
                            ),
                            (
                                "rename",
                                JsonValue::obj([("prepareSupport", JsonValue::Bool(true))]),
                            ),
                            (
                                "codeAction",
                                JsonValue::obj([(
                                    "codeActionLiteralSupport",
                                    JsonValue::obj([(
                                        "codeActionKind",
                                        JsonValue::obj([(
                                            "valueSet",
                                            JsonValue::Array(vec![
                                                JsonValue::String("quickfix".into()),
                                                JsonValue::String("refactor".into()),
                                                JsonValue::String("refactor.extract".into()),
                                                JsonValue::String("refactor.inline".into()),
                                                JsonValue::String("refactor.rewrite".into()),
                                                JsonValue::String("source".into()),
                                                JsonValue::String("source.organizeImports".into()),
                                            ]),
                                        )]),
                                    )]),
                                )]),
                            ),
                            ("inlayHint", JsonValue::obj([])),
                            ("formatting", JsonValue::obj([])),
                            ("documentHighlight", JsonValue::obj([])),
                            ("publishDiagnostics", JsonValue::obj([])),
                        ]),
                    ),
                    ("workspace", JsonValue::obj(workspace_capabilities)),
                ]),
            ),
        ]);

        let result = self.request("initialize", params)?;
        if let Some(info) = result.get("serverInfo") {
            self.server_name = info.get("name").and_then(|v| v.as_str()).map(String::from);
            self.server_version = info.get("version").and_then(|v| v.as_str()).map(|raw| {
                // gopls encodes full Go buildinfo JSON inside serverInfo.version; extract clean Version if present.
                if raw.starts_with('{') {
                    if let Ok(parsed) = parse_json(raw) {
                        if let Some(ver) = parsed.get("Version").and_then(|v| v.as_str()) {
                            return ver.to_string();
                        }
                    }
                }
                raw.to_string()
            });
        }

        self.notify("initialized", JsonValue::obj([]))?;
        Ok(())
    }

    /// Sends `textDocument/didOpen` with explicit in-memory `text` and `language_id`.
    pub fn did_open_text(
        &mut self,
        file_path: &Path,
        language_id: &str,
        version: i64,
        text: &str,
    ) -> io::Result<String> {
        let uri = self.resolve_uri(file_path)?;
        let lang = if language_id.is_empty() {
            self.languages.first().map_or("plaintext", String::as_str)
        } else {
            language_id
        };
        let params = JsonValue::obj([(
            "textDocument",
            JsonValue::obj([
                ("uri", JsonValue::String(uri.clone())),
                ("languageId", JsonValue::String(lang.to_string())),
                ("version", JsonValue::Number(version as f64)),
                ("text", JsonValue::String(text.to_string())),
            ]),
        )]);
        self.notify("textDocument/didOpen", params)?;
        self.shared
            .doc_texts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uri.clone(), text.to_string());
        Ok(uri)
    }

    /// Sends `textDocument/didOpen` for `file_path` (absolute or relative to workspace root).
    pub fn did_open(&mut self, file_path: &Path) -> io::Result<String> {
        let abs = if file_path.is_absolute() {
            fs::canonicalize(file_path)?
        } else {
            fs::canonicalize(self.workspace_root.join(file_path))?
        };
        let text = fs::read_to_string(&abs)?;
        self.did_open_text(&abs, "", 1, &text)
    }

    pub fn did_change(
        &mut self,
        file_path: &Path,
        version: i64,
        full_text: &str,
    ) -> io::Result<()> {
        let uri = self.resolve_uri(file_path)?;
        self.shared
            .doc_texts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uri.clone(), full_text.to_string());
        let params = JsonValue::obj([
            (
                "textDocument",
                JsonValue::obj([
                    ("uri", JsonValue::String(uri)),
                    ("version", JsonValue::Number(version as f64)),
                ]),
            ),
            (
                "contentChanges",
                JsonValue::Array(vec![JsonValue::obj([(
                    "text",
                    JsonValue::String(full_text.to_string()),
                )])]),
            ),
        ]);
        self.notify("textDocument/didChange", params)
    }

    pub fn did_save(&mut self, file_path: &Path) -> io::Result<()> {
        let uri = self.resolve_uri(file_path)?;
        self.notify(
            "textDocument/didSave",
            JsonValue::obj([(
                "textDocument",
                JsonValue::obj([("uri", JsonValue::String(uri))]),
            )]),
        )
    }

    pub fn did_close(&mut self, file_path: &Path) -> io::Result<()> {
        // After a case-only rename on a case-insensitive filesystem (`util.go` -> `Util.go`,
        // or its directory `src` -> `Src`) the old path still resolves, to the new name: close
        // the URI the document was opened with. That is the path as given or, below a
        // symlinked directory, its file name in the resolved directory; otherwise the resolved
        // path, as for a symlinked file.
        let abs = self.workspace_root.join(file_path);
        let as_given = path_to_file_uri(&abs);
        let in_resolved_dir = || {
            abs.parent()
                .and_then(|dir| fs::canonicalize(dir).ok())
                .zip(abs.file_name())
                .map(|(dir, name)| path_to_file_uri(&dir.join(name)))
        };
        let mut texts = self
            .shared
            .doc_texts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let uri = if texts.contains_key(&as_given) {
            as_given
        } else {
            match in_resolved_dir().filter(|uri| texts.contains_key(uri)) {
                Some(uri) => uri,
                None => self.resolve_uri(file_path)?,
            }
        };
        texts.remove(&uri);
        drop(texts);
        self.notify(
            "textDocument/didClose",
            JsonValue::obj([(
                "textDocument",
                JsonValue::obj([("uri", JsonValue::String(uri))]),
            )]),
        )
    }

    /// Sends one `workspace/didChangeWatchedFiles` with the changes the server watches: those
    /// matching a watcher it registered or, while it has none, those in its languages. A server
    /// that watches files itself gets nothing.
    pub fn did_change_watched_files(&mut self, changes: &[WatchedFileChange]) -> io::Result<()> {
        if self.watches_files_itself {
            return Ok(());
        }
        let events: Vec<JsonValue> = {
            let file_watchers = self
                .shared
                .file_watchers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            changes
                .iter()
                .filter(|change| {
                    if file_watchers.is_empty() {
                        self.languages
                            .iter()
                            .any(|l| l.eq_ignore_ascii_case(&change.language_id))
                    } else {
                        file_watchers.values().flatten().any(|w| w.matches(change))
                    }
                })
                .map(|change| {
                    JsonValue::obj([
                        ("uri", JsonValue::String(path_to_file_uri(&change.path))),
                        ("type", JsonValue::Number(change.kind.lsp_type())),
                    ])
                })
                .collect()
        };
        if events.is_empty() {
            return Ok(());
        }
        self.notify(
            DID_CHANGE_WATCHED_FILES,
            JsonValue::obj([("changes", JsonValue::Array(events))]),
        )
    }

    pub fn goto_implementation(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<Vec<LspLocation>> {
        let params = self.pos_params(file_path, line_1based, col_1based)?;
        let res = self.request("textDocument/implementation", params)?;
        Ok(self.char_locations(&res))
    }

    pub fn goto_type_definition(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<Vec<LspLocation>> {
        let params = self.pos_params(file_path, line_1based, col_1based)?;
        let res = self.request("textDocument/typeDefinition", params)?;
        Ok(self.char_locations(&res))
    }

    pub fn references(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
        include_declaration: bool,
    ) -> io::Result<Vec<LspLocation>> {
        let mut params = self.pos_params(file_path, line_1based, col_1based)?;
        if let JsonValue::Object(map) = &mut params {
            let context = [("includeDeclaration", JsonValue::Bool(include_declaration))];
            map.insert("context".into(), JsonValue::obj(context));
        }
        let res = self.request("textDocument/references", params)?;
        Ok(self.char_locations(&res))
    }

    pub fn completion(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<Vec<LspCompletionItem>> {
        let params = self.pos_params(file_path, line_1based, col_1based)?;
        let res = self.request("textDocument/completion", params)?;
        let arr = res
            .get("items")
            .and_then(|v| v.as_array())
            .or_else(|| res.as_array());
        let mut items = Vec::new();
        if let Some(list) = arr {
            for item in list {
                if let Some(label) = item.get("label").and_then(|v| v.as_str()) {
                    let documentation = item.get("documentation").and_then(extract_markup_string);
                    let text_edit = item.get("textEdit").and_then(parse_text_edit);
                    let additional_text_edits = item
                        .get("additionalTextEdits")
                        .and_then(|v| v.as_array())
                        .map(|a| a.iter().filter_map(parse_text_edit).collect())
                        .unwrap_or_default();
                    items.push(LspCompletionItem {
                        label: label.to_string(),
                        detail: item
                            .get("detail")
                            .and_then(|v| v.as_str())
                            .map(String::from),
                        documentation,
                        kind: item.get("kind").and_then(|v| v.as_i64()).unwrap_or(0),
                        insert_text: item
                            .get("insertText")
                            .and_then(|v| v.as_str())
                            .map(String::from),
                        sort_text: item
                            .get("sortText")
                            .and_then(|v| v.as_str())
                            .map(String::from),
                        filter_text: item
                            .get("filterText")
                            .and_then(|v| v.as_str())
                            .map(String::from),
                        text_edit,
                        additional_text_edits,
                    });
                }
            }
        }
        Ok(items)
    }

    pub fn signature_help(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<Option<LspSignatureHelp>> {
        let params = self.pos_params(file_path, line_1based, col_1based)?;
        let res = self.request("textDocument/signatureHelp", params)?;
        let Some(sigs_arr) = res.get("signatures").and_then(|v| v.as_array()) else {
            return Ok(None);
        };
        if sigs_arr.is_empty() {
            return Ok(None);
        }
        let mut signatures = Vec::new();
        for s in sigs_arr {
            let Some(label) = s.get("label").and_then(|v| v.as_str()) else {
                continue;
            };
            let documentation = s.get("documentation").and_then(extract_markup_string);
            let mut parameters = Vec::new();
            if let Some(params_arr) = s.get("parameters").and_then(|v| v.as_array()) {
                for p in params_arr {
                    let p_label = if let Some(str_l) = p.get("label").and_then(|v| v.as_str()) {
                        str_l.to_string()
                    } else if let Some(pair) = p.get("label").and_then(|v| v.as_array()) {
                        let a = pair.first().and_then(|v| v.as_i64()).unwrap_or(0).max(0) as usize;
                        let b = pair.get(1).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as usize;
                        label.chars().skip(a).take(b.saturating_sub(a)).collect()
                    } else {
                        String::new()
                    };
                    parameters.push(LspParameterInfo {
                        label: p_label,
                        documentation: p.get("documentation").and_then(extract_markup_string),
                    });
                }
            }
            signatures.push(LspSignatureInfo {
                label: label.to_string(),
                documentation,
                parameters,
            });
        }
        if signatures.is_empty() {
            return Ok(None);
        }
        let active_signature = res
            .get("activeSignature")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0) as usize;
        let active_parameter = res
            .get("activeParameter")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0) as usize;
        Ok(Some(LspSignatureHelp {
            signatures,
            active_signature,
            active_parameter,
        }))
    }

    pub fn prepare_rename(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<Option<LspPrepareRename>> {
        let uri = self.resolve_uri(file_path)?;
        let params = self.pos_params(file_path, line_1based, col_1based)?;
        let res = self.request("textDocument/prepareRename", params)?;
        if matches!(res, JsonValue::Null) {
            return Ok(None);
        }
        let range = res.get("range").unwrap_or(&res);
        let Some(start) = range.get("start") else {
            return Ok(None);
        };
        let Some(end) = range.get("end") else {
            return Ok(None);
        };
        let (start_line, start_col) = self.char_position(&uri, start);
        let (end_line, end_col) = self.char_position(&uri, end);
        Ok(Some(LspPrepareRename {
            start_line,
            start_col,
            end_line,
            end_col,
            placeholder: res
                .get("placeholder")
                .and_then(|v| v.as_str())
                .map(String::from),
        }))
    }

    pub fn rename(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
        new_name: &str,
    ) -> io::Result<BTreeMap<String, Vec<LspTextEdit>>> {
        Ok(self
            .rename_workspace(file_path, line_1based, col_1based, new_name)?
            .changes)
    }

    pub fn rename_workspace(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
        new_name: &str,
    ) -> io::Result<LspWorkspaceEdit> {
        let mut params = self.pos_params(file_path, line_1based, col_1based)?;
        if let JsonValue::Object(map) = &mut params {
            map.insert("newName".into(), JsonValue::String(new_name.to_string()));
        }
        let res = self.request("textDocument/rename", params)?;
        Ok(parse_workspace_edit(&res))
    }

    pub fn code_actions(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<Vec<LspCodeAction>> {
        self.code_actions_range(file_path, line_1based, col_1based, line_1based, col_1based)
    }

    pub fn code_actions_range(
        &mut self,
        file_path: &Path,
        start_line: u32,
        start_col: u32,
        end_line: u32,
        end_col: u32,
    ) -> io::Result<Vec<LspCodeAction>> {
        let uri = self.resolve_uri(file_path)?;
        let (l0, l1) = (start_line.saturating_sub(1), end_line.saturating_sub(1));
        let start = JsonValue::obj([
            ("line", JsonValue::Number(l0 as f64)),
            (
                "character",
                JsonValue::Number(
                    self.char_col_to_utf16(&uri, l0, start_col.saturating_sub(1)) as f64,
                ),
            ),
        ]);
        let end = JsonValue::obj([
            ("line", JsonValue::Number(l1 as f64)),
            (
                "character",
                JsonValue::Number(
                    self.char_col_to_utf16(&uri, l1, end_col.saturating_sub(1)) as f64
                ),
            ),
        ]);
        // Diagnostics touching the requested lines, as the server published them: quick fixes
        // (gopls, ruff, pyright, rust-analyzer) are derived from this list.
        let overlapping: Vec<JsonValue> = self
            .shared
            .raw_diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&uri)
            .map(|list| {
                list.iter()
                    .filter(|d| {
                        let line_of = |which: &str| {
                            d.get("range")
                                .and_then(|r| r.get(which))
                                .and_then(|p| p.get("line"))
                                .and_then(|v| v.as_i64())
                                .unwrap_or(-1)
                        };
                        let (ds, de) = (line_of("start"), line_of("end"));
                        ds <= i64::from(l1) && de >= i64::from(l0)
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let params = JsonValue::obj([
            (
                "textDocument",
                JsonValue::obj([("uri", JsonValue::String(uri))]),
            ),
            ("range", JsonValue::obj([("start", start), ("end", end)])),
            (
                "context",
                JsonValue::obj([("diagnostics", JsonValue::Array(overlapping))]),
            ),
        ]);
        let res = self.request("textDocument/codeAction", params)?;
        let mut out = Vec::new();
        if let Some(arr) = res.as_array() {
            for item in arr {
                if let Some(title) = item.get("title").and_then(|v| v.as_str()) {
                    let edit = item
                        .get("edit")
                        .map(parse_workspace_edit)
                        .filter(|e| !e.is_empty());
                    let command = item
                        .get("command")
                        .and_then(|c| c.get("command").or(Some(c)))
                        .and_then(|v| v.as_str())
                        .map(String::from);
                    let is_preferred =
                        matches!(item.get("isPreferred"), Some(JsonValue::Bool(true)));
                    out.push(LspCodeAction {
                        title: title.to_string(),
                        kind: item.get("kind").and_then(|v| v.as_str()).map(String::from),
                        is_preferred,
                        edit,
                        command,
                    });
                }
            }
        }
        Ok(out)
    }

    pub fn document_highlight(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<Vec<LspDocumentHighlight>> {
        let uri = self.resolve_uri(file_path)?;
        let params = self.pos_params(file_path, line_1based, col_1based)?;
        let res = self.request("textDocument/documentHighlight", params)?;
        let mut out = Vec::new();
        if let Some(arr) = res.as_array() {
            for item in arr {
                let Some(range) = item.get("range") else {
                    continue;
                };
                let Some(start) = range.get("start") else {
                    continue;
                };
                let Some(end) = range.get("end") else {
                    continue;
                };
                let (start_line, start_col) = self.char_position(&uri, start);
                let (end_line, end_col) = self.char_position(&uri, end);
                out.push(LspDocumentHighlight {
                    start_line,
                    start_col,
                    end_line,
                    end_col,
                    kind: item.get("kind").and_then(|v| v.as_i64()).unwrap_or(1),
                });
            }
        }
        Ok(out)
    }

    pub fn inlay_hints(
        &mut self,
        file_path: &Path,
        start_line: u32,
        end_line: u32,
    ) -> io::Result<Vec<LspInlayHint>> {
        let uri = self.resolve_uri(file_path)?;
        let hint_uri = uri.clone();
        let params = JsonValue::obj([
            (
                "textDocument",
                JsonValue::obj([("uri", JsonValue::String(uri))]),
            ),
            (
                "range",
                JsonValue::obj([
                    (
                        "start",
                        JsonValue::obj([
                            (
                                "line",
                                JsonValue::Number(start_line.saturating_sub(1) as f64),
                            ),
                            ("character", JsonValue::Number(0.0)),
                        ]),
                    ),
                    (
                        "end",
                        JsonValue::obj([
                            ("line", JsonValue::Number(end_line.saturating_sub(1) as f64)),
                            ("character", JsonValue::Number(0.0)),
                        ]),
                    ),
                ]),
            ),
        ]);
        let res = self.request("textDocument/inlayHint", params)?;
        let mut out = Vec::new();
        if let Some(arr) = res.as_array() {
            for item in arr {
                let Some(pos) = item.get("position") else {
                    continue;
                };
                let label = if let Some(s) = item.get("label").and_then(|v| v.as_str()) {
                    s.to_string()
                } else if let Some(parts) = item.get("label").and_then(|v| v.as_array()) {
                    parts
                        .iter()
                        .filter_map(|p| p.get("value").and_then(|v| v.as_str()))
                        .collect::<Vec<_>>()
                        .join("")
                } else {
                    continue;
                };
                let line0 = pos.get("line").and_then(|v| v.as_i64()).unwrap_or(0) as u32;
                let u16col = pos.get("character").and_then(|v| v.as_i64()).unwrap_or(0) as u32;
                out.push(LspInlayHint {
                    line: line0 + 1,
                    column: self.utf16_col_to_char(&hint_uri, line0, u16col) + 1,
                    label,
                    kind: item.get("kind").and_then(|v| v.as_i64()).unwrap_or(1),
                });
            }
        }
        Ok(out)
    }

    pub fn formatting(
        &mut self,
        file_path: &Path,
        tab_size: usize,
        insert_spaces: bool,
    ) -> io::Result<Vec<LspTextEdit>> {
        let uri = self.resolve_uri(file_path)?;
        let params = JsonValue::obj([
            (
                "textDocument",
                JsonValue::obj([("uri", JsonValue::String(uri))]),
            ),
            (
                "options",
                JsonValue::obj([
                    ("tabSize", JsonValue::Number(tab_size.max(1) as f64)),
                    ("insertSpaces", JsonValue::Bool(insert_spaces)),
                ]),
            ),
        ]);
        let res = self.request("textDocument/formatting", params)?;
        let edits = res
            .as_array()
            .map(|a| a.iter().filter_map(parse_text_edit).collect())
            .unwrap_or_default();
        Ok(edits)
    }

    /// Returns the full diagnostic set of every document whose diagnostics changed since the
    /// previous call. A document whose problems were all fixed is reported with an empty list,
    /// so the caller can clear it.
    pub fn take_diagnostics(&mut self) -> Vec<PublishedDiagnostics> {
        let changed = std::mem::take(
            &mut *self
                .shared
                .changed_diagnostics
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        let diags = self
            .shared
            .diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        changed
            .into_iter()
            .map(|uri| PublishedDiagnostics {
                diagnostics: diags.get(&uri).cloned().unwrap_or_default(),
                uri,
            })
            .collect()
    }

    /// Registers a callback run (on the reader thread) whenever new diagnostics arrive, so the
    /// owner can publish them without waiting for its next request.
    pub fn set_diagnostics_hook(&self, hook: Box<dyn Fn() + Send>) {
        *self
            .shared
            .on_diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// `false` once the server process closed its output (crashed or exited).
    pub fn is_alive(&self) -> bool {
        self.shared.alive.load(Ordering::SeqCst)
    }

    /// `false` once several requests in a row timed out while the server sent nothing at all,
    /// or it left too much of its input unread: it is running but hung, and only a restart
    /// helps.
    pub fn is_responsive(&self) -> bool {
        self.silent_timeouts < MAX_SILENT_TIMEOUTS
            && !self.shared.input_stalled.load(Ordering::SeqCst)
    }

    /// Sets how long a request may take before it is cancelled ([`LSP_REQUEST_TIMEOUT`] by
    /// default; `initialize` always gets a minute).
    pub fn set_request_timeout(&mut self, timeout: Duration) {
        self.request_timeout = timeout;
    }

    /// Converts a 0-based character column on `line0` of `uri` into LSP UTF-16 code units.
    fn char_col_to_utf16(&self, uri: &str, line0: u32, char_col0: u32) -> u32 {
        let texts = self
            .shared
            .doc_texts
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match texts.get(uri).and_then(|t| nth_line(t, line0 as usize)) {
            Some(line) => line
                .chars()
                .take(char_col0 as usize)
                .map(char::len_utf16)
                .sum::<usize>() as u32,
            None => char_col0,
        }
    }

    /// Converts a 0-based LSP UTF-16 column on `line0` of `uri` into a character column.
    fn utf16_col_to_char(&self, uri: &str, line0: u32, utf16_col0: u32) -> u32 {
        self.shared.utf16_col_to_char(uri, line0, utf16_col0)
    }

    /// An LSP `Position` in the open document `uri` as a 1-based line and character column.
    fn char_position(&self, uri: &str, pos: &JsonValue) -> (u32, u32) {
        let field = |name: &str| pos.get(name).and_then(|v| v.as_i64()).unwrap_or(0).max(0) as u32;
        let line0 = field("line");
        (
            line0 + 1,
            self.utf16_col_to_char(uri, line0, field("character")) + 1,
        )
    }

    /// The locations in a definition/references answer, with character columns.
    fn char_locations(&self, res: &JsonValue) -> Vec<LspLocation> {
        let mut locations = parse_locations(res);
        self.shared.locations_to_char_cols(&mut locations);
        locations
    }

    fn resolve_uri(&self, file_path: &Path) -> io::Result<String> {
        let abs = self.workspace_root.join(file_path);
        // A file deleted on disk (its tab is closed, or still edited) has no canonical path:
        // resolve its directory so the URI matches the one it was opened with.
        let canonical = fs::canonicalize(&abs)
            .ok()
            .or_else(|| Some(fs::canonicalize(abs.parent()?).ok()?.join(abs.file_name()?)))
            .unwrap_or(abs);
        Ok(path_to_file_uri(&canonical))
    }

    fn pos_params(
        &self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<JsonValue> {
        let uri = self.resolve_uri(file_path)?;
        let line0 = line_1based.saturating_sub(1);
        let character = self.char_col_to_utf16(&uri, line0, col_1based.saturating_sub(1));
        Ok(JsonValue::obj([
            (
                "textDocument",
                JsonValue::obj([("uri", JsonValue::String(uri))]),
            ),
            (
                "position",
                JsonValue::obj([
                    ("line", JsonValue::Number(line0 as f64)),
                    ("character", JsonValue::Number(character as f64)),
                ]),
            ),
        ]))
    }

    /// Queries `textDocument/definition` at 1-based `(line, col)` in `file_path`.
    pub fn goto_definition(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<Vec<LspLocation>> {
        let params = self.pos_params(file_path, line_1based, col_1based)?;
        let res = self.request("textDocument/definition", params)?;
        Ok(self.char_locations(&res))
    }

    /// Queries `textDocument/hover` at 1-based `(line, col)` in `file_path`.
    pub fn hover(
        &mut self,
        file_path: &Path,
        line_1based: u32,
        col_1based: u32,
    ) -> io::Result<Option<String>> {
        let params = self.pos_params(file_path, line_1based, col_1based)?;
        let res = self.request("textDocument/hover", params)?;
        let text = res.get("contents").and_then(extract_hover_contents);
        Ok(text)
    }

    /// Queries `workspace/symbol` via `gopls`.
    pub fn workspace_symbol(&mut self, query: &str) -> io::Result<Vec<LspSymbolInfo>> {
        let params = JsonValue::obj([("query", JsonValue::String(query.to_string()))]);
        let res = self.request("workspace/symbol", params)?;
        let mut out = Vec::new();
        if let Some(arr) = res.as_array() {
            for item in arr {
                let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let kind = item.get("kind").and_then(|v| v.as_i64()).unwrap_or(0);
                let container = item
                    .get("containerName")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                if let Some(loc_val) = item.get("location") {
                    if let Some(location) = parse_single_location(loc_val) {
                        out.push(LspSymbolInfo {
                            name: name.to_string(),
                            kind,
                            container,
                            location,
                        });
                    }
                }
            }
        }
        self.shared
            .locations_to_char_cols(out.iter_mut().map(|s| &mut s.location));
        Ok(out)
    }

    /// Gracefully shuts down `gopls`.
    pub fn shutdown(mut self) -> io::Result<()> {
        if self.is_alive() {
            let _ = self.request_with_timeout(
                "shutdown",
                JsonValue::Null,
                std::time::Duration::from_secs(2),
            );
            let _ = self.notify("exit", JsonValue::Null);
        }
        // Give it a moment to exit on its own; `Drop` kills it otherwise.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Ok(())
    }

    fn request(&mut self, method: &str, params: JsonValue) -> io::Result<JsonValue> {
        let timeout = if method == "initialize" {
            Duration::from_secs(60)
        } else {
            self.request_timeout
        };
        self.request_with_timeout(method, params, timeout)
    }

    /// Sends a request and waits for its response; on timeout the request is cancelled with
    /// `$/cancelRequest` and `ErrorKind::TimedOut` is returned.
    fn request_with_timeout(
        &mut self,
        method: &str,
        params: JsonValue,
        timeout: std::time::Duration,
    ) -> io::Result<JsonValue> {
        if !self.is_alive() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "LSP server is not running",
            ));
        }
        let id = self.next_id;
        self.next_id += 1;
        let (tx, rx) = mpsc::channel();
        self.shared
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let msg = JsonValue::obj([
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Number(id as f64)),
            ("method", JsonValue::String(method.into())),
            ("params", params),
        ]);
        let received_before = self.shared.received.load(Ordering::SeqCst);
        if let Err(e) = self.shared.send(&msg) {
            self.shared
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(e);
        }
        let reply = rx.recv_timeout(timeout);
        // A timeout counts only if nothing at all came from the server meanwhile: a busy server
        // still answers earlier (cancelled) requests or sends notifications.
        let silent = matches!(reply, Err(mpsc::RecvTimeoutError::Timeout))
            && self.shared.received.load(Ordering::SeqCst) == received_before;
        self.silent_timeouts = if silent { self.silent_timeouts + 1 } else { 0 };
        match reply {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(err)) => Err(io::Error::other(format!("LSP error for {method}: {err}"))),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.shared
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                let _ = self.notify(
                    "$/cancelRequest",
                    JsonValue::obj([("id", JsonValue::Number(id as f64))]),
                );
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("LSP request {method} timed out"),
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "LSP server exited",
            )),
        }
    }

    fn notify(&mut self, method: &str, params: JsonValue) -> io::Result<()> {
        let msg = JsonValue::obj([
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("method", JsonValue::String(method.into())),
            ("params", params),
        ]);
        self.send_message(&msg)
    }

    fn send_message(&mut self, msg: &JsonValue) -> io::Result<()> {
        self.shared.send(msg)
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        // Close the server's input: a child that outlives the stop below (a Windows `.cmd`
        // wrapper's `node.exe`, a process that left the group) then sees EOF and exits, which
        // also ends the detached reader.
        self.shared
            .outgoing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        glcode_common::process::terminate_tree(&mut self.child, SERVER_STOP_GRACE);
    }
}

/// `file:` URI of an absolute path: `/home/u/app` -> `file:///home/u/app`, `C:\app` ->
/// `file:///C:/app`, `\\server\share\app` -> `file://server/share/app`.
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    #[cfg(windows)]
    let raw = windows_path_to_uri_path(&raw);
    // RFC 3986: keep unreserved characters, `/` and `:`; percent-encode every other byte of the
    // UTF-8 path (`~/Документы/app` -> `file:///home/u/%D0%94...`).
    let mut encoded = String::with_capacity(raw.len() + 8);
    encoded.push_str("file://");
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                encoded.push(b as char)
            }
            _ => encoded.push_str(&format!("%{b:02X}")),
        }
    }
    encoded
}

/// Path of a `file:` URI, in any of the spellings servers use.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let stripped = uri.strip_prefix("file://")?;
    // Optional authority (`file://localhost/...`).
    let stripped = stripped
        .strip_prefix("localhost")
        .filter(|rest| rest.starts_with('/'))
        .unwrap_or(stripped);
    let mut bytes = Vec::with_capacity(stripped.len());
    let src = stripped.as_bytes();
    let mut i = 0;
    while i < src.len() {
        if src[i] == b'%' && i + 2 < src.len() {
            let hex = std::str::from_utf8(&src[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                bytes.push(v);
                i += 3;
                continue;
            }
        }
        bytes.push(src[i]);
        i += 1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
    }
    #[cfg(not(unix))]
    {
        let uri_path = String::from_utf8_lossy(&bytes);
        Some(PathBuf::from(windows_path_from_uri_path(&uri_path)))
    }
}

/// What follows `file://` in the URI of a Windows path, before percent-encoding:
/// `C:\dir` -> `/C:/dir`, `\\server\share` -> `server/share`.
#[cfg(any(windows, test))]
fn windows_path_to_uri_path(path: &str) -> String {
    let plain = verbatim_to_plain(path).unwrap_or_else(|| path.to_string());
    let slashes = plain.replace('\\', "/");
    match slashes.strip_prefix("//") {
        Some(unc) => unc.to_string(),
        None if slashes.starts_with('/') => slashes,
        None => format!("/{slashes}"),
    }
}

/// The reverse of [`windows_path_to_uri_path`]. Also takes `//server/share` (Java's spelling)
/// and a lower-case drive letter (VS Code's), which becomes upper-case as in canonical paths.
#[cfg(any(windows, test))]
fn windows_path_from_uri_path(uri_path: &str) -> String {
    let path = uri_path.replace('/', r"\");
    match path.strip_prefix('\\') {
        None => format!(r"\\{path}"),
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => {
            rest[..1].to_ascii_uppercase() + &rest[1..]
        }
        Some(_) => path,
    }
}

/// Line `n` (0-based) of `text`, without its terminator.
fn nth_line(text: &str, n: usize) -> Option<&str> {
    text.split('\n')
        .nth(n)
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
}

/// Character index reached after `utf16_col` UTF-16 code units of `line`.
fn utf16_to_char_col(line: &str, utf16_col: usize) -> usize {
    let mut units = 0usize;
    for (idx, ch) in line.chars().enumerate() {
        if units >= utf16_col {
            return idx;
        }
        units += ch.len_utf16();
    }
    line.chars().count()
}

fn parse_locations(val: &JsonValue) -> Vec<LspLocation> {
    if let Some(arr) = val.as_array() {
        arr.iter().filter_map(parse_single_location).collect()
    } else if let Some(loc) = parse_single_location(val) {
        vec![loc]
    } else {
        Vec::new()
    }
}

fn parse_single_location(val: &JsonValue) -> Option<LspLocation> {
    let uri = val
        .get("uri")
        .or_else(|| val.get("targetUri"))
        .and_then(|v| v.as_str())?
        .to_string();
    let range = val
        .get("range")
        .or_else(|| val.get("targetSelectionRange"))?;
    let start = range.get("start")?;
    let end = range.get("end")?;
    Some(LspLocation {
        path: file_uri_to_path(&uri),
        uri,
        start_line: start.get("line").and_then(|v| v.as_i64()).unwrap_or(0) as u32 + 1,
        start_col: start.get("character").and_then(|v| v.as_i64()).unwrap_or(0) as u32 + 1,
        end_line: end.get("line").and_then(|v| v.as_i64()).unwrap_or(0) as u32 + 1,
        end_col: end.get("character").and_then(|v| v.as_i64()).unwrap_or(0) as u32 + 1,
    })
}

fn parse_text_edit(val: &JsonValue) -> Option<LspTextEdit> {
    let range = val.get("range")?;
    let start = range.get("start")?;
    let end = range.get("end")?;
    let new_text = val.get("newText").and_then(|v| v.as_str())?.to_string();
    Some(LspTextEdit {
        start_line: start.get("line").and_then(|v| v.as_i64()).unwrap_or(0) as u32 + 1,
        start_col: start.get("character").and_then(|v| v.as_i64()).unwrap_or(0) as u32 + 1,
        end_line: end.get("line").and_then(|v| v.as_i64()).unwrap_or(0) as u32 + 1,
        end_col: end.get("character").and_then(|v| v.as_i64()).unwrap_or(0) as u32 + 1,
        new_text,
    })
}

fn parse_workspace_edit(val: &JsonValue) -> LspWorkspaceEdit {
    let mut changes: BTreeMap<String, Vec<LspTextEdit>> = BTreeMap::new();
    if let Some(JsonValue::Object(map)) = val.get("changes") {
        for (doc_uri, edits_val) in map {
            if let Some(arr) = edits_val.as_array() {
                let edits: Vec<LspTextEdit> = arr.iter().filter_map(parse_text_edit).collect();
                if !edits.is_empty() {
                    changes.entry(doc_uri.clone()).or_default().extend(edits);
                }
            }
        }
    }
    if let Some(arr) = val.get("documentChanges").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(uri) = item
                .get("textDocument")
                .and_then(|td| td.get("uri"))
                .and_then(|v| v.as_str())
            {
                if let Some(edits_arr) = item.get("edits").and_then(|v| v.as_array()) {
                    let edits: Vec<LspTextEdit> =
                        edits_arr.iter().filter_map(parse_text_edit).collect();
                    if !edits.is_empty() {
                        changes.entry(uri.to_string()).or_default().extend(edits);
                    }
                }
            }
        }
    }
    LspWorkspaceEdit { changes }
}

fn extract_markup_string(val: &JsonValue) -> Option<String> {
    if let Some(s) = val.as_str() {
        return Some(s.to_string());
    }
    if let Some(s) = val.get("value").and_then(|v| v.as_str()) {
        return Some(s.to_string());
    }
    None
}

fn extract_hover_contents(val: &JsonValue) -> Option<String> {
    if let Some(s) = extract_markup_string(val) {
        return Some(s);
    }
    if let Some(arr) = val.as_array() {
        let parts: Vec<String> = arr.iter().filter_map(extract_markup_string).collect();
        if !parts.is_empty() {
            return Some(parts.join("\n\n"));
        }
    }
    None
}

#[cfg(test)]
mod uri_and_position_tests {
    use super::*;

    #[test]
    fn file_uris_are_percent_encoded_and_round_trip() {
        let p = Path::new("/home/u/Документы/my app#1/main.go");
        let uri = path_to_file_uri(p);
        assert!(uri.is_ascii(), "{uri}");
        assert_eq!(
            uri,
            "file:///home/u/%D0%94%D0%BE%D0%BA%D1%83%D0%BC%D0%B5%D0%BD%D1%82%D1%8B/my%20app%231/main.go"
        );
        assert_eq!(file_uri_to_path(&uri).unwrap(), p);
        // Lower-case escapes from servers decode too.
        assert_eq!(
            file_uri_to_path("file:///tmp/%d0%b0.rs").unwrap(),
            Path::new("/tmp/а.rs")
        );
    }

    #[test]
    fn windows_paths_convert_to_uri_paths_and_back() {
        for (path, uri_path) in [
            (r"C:\Users\dev\app\main.go", "/C:/Users/dev/app/main.go"),
            (r"C:\", "/C:/"),
            (r"\\server\share\x.go", "server/share/x.go"),
        ] {
            assert_eq!(windows_path_to_uri_path(path), uri_path);
            assert_eq!(windows_path_from_uri_path(uri_path), path);
        }
        // `fs::canonicalize` returns verbatim paths.
        let verbatim = windows_path_to_uri_path(r"\\?\C:\dev\app");
        assert_eq!(verbatim, "/C:/dev/app");
        let verbatim_unc = windows_path_to_uri_path(r"\\?\UNC\server\share\x.go");
        assert_eq!(verbatim_unc, "server/share/x.go");
        // Other spellings servers use: `file:///c%3A/...` and `file:////server/...`.
        assert_eq!(windows_path_from_uri_path("/c:/dev/app"), r"C:\dev\app");
        let java_unc = windows_path_from_uri_path("//server/share/x.go");
        assert_eq!(java_unc, r"\\server\share\x.go");
    }

    #[cfg(windows)]
    #[test]
    fn windows_file_uris_round_trip() {
        let uri = path_to_file_uri(Path::new(r"\\?\C:\Users\dev\my app\main.go"));
        assert_eq!(uri, "file:///C:/Users/dev/my%20app/main.go");
        let path = Path::new(r"C:\Users\dev\my app\main.go");
        assert_eq!(file_uri_to_path(&uri).unwrap(), path);
        let vs_code = "file:///c%3A/Users/dev/my%20app/main.go";
        assert_eq!(file_uri_to_path(vs_code).unwrap(), path);
        let unc = path_to_file_uri(Path::new(r"\\server\share\x.go"));
        assert_eq!(unc, "file://server/share/x.go");
        let nas = Path::new(r"\\localhost-nas\share\x.go");
        assert_eq!(file_uri_to_path(&path_to_file_uri(nas)).unwrap(), nas);
    }

    #[test]
    fn diagnostics_are_stored_under_our_spelling_of_the_uri() {
        let (outgoing, _writer) = mpsc::channel();
        let shared = ClientShared::new(outgoing, Arc::new(AtomicUsize::new(0)));
        let uri = path_to_file_uri(Path::new("/tmp/a+b/main.go"));
        assert_eq!(uri, "file:///tmp/a%2Bb/main.go");
        shared
            .doc_texts
            .lock()
            .unwrap()
            .insert(uri.clone(), "_ = \"😀\"; x".into());

        // gopls does not encode `+`.
        let params = parse_json(
            r#"{"uri": "file:///tmp/a+b/main.go", "diagnostics": [{"message": "undefined: x",
                "range": {"start": {"line": 0, "character": 10}, "end": {"line": 0, "character": 11}}}]}"#,
        )
        .unwrap();
        shared.record_published_diagnostics(&params);
        // The column is converted with the document's text: the emoji is two UTF-16 units.
        let diagnostics = shared.diagnostics.lock().unwrap();
        assert_eq!(diagnostics[&uri][0].column, 10);
        // Quick fixes look the raw diagnostics up by the same URI.
        assert!(shared.raw_diagnostics.lock().unwrap().contains_key(&uri));
    }

    #[test]
    fn location_columns_are_converted_with_the_text_the_server_sees() {
        let (outgoing, _writer) = mpsc::channel();
        let shared = ClientShared::new(outgoing, Arc::new(AtomicUsize::new(0)));
        let uri = path_to_file_uri(Path::new("/tmp/a+b/main.go"));
        let text = "😀 x\n_ = \"😀😀\"; y\n";
        shared.doc_texts.lock().unwrap().insert(uri, text.into());

        // gopls does not encode `+`. The first range spans two lines; the second file cannot
        // be read.
        let answer = parse_json(
            r#"[{"uri": "file:///tmp/a+b/main.go", "range": {"start": {"line": 0, "character": 3},
                    "end": {"line": 1, "character": 12}}},
                {"uri": "file:///nonexistent/glcode/x.go", "range": {"start": {"line": 0,
                    "character": 3}, "end": {"line": 0, "character": 4}}}]"#,
        )
        .unwrap();
        let mut locations = parse_locations(&answer);
        shared.locations_to_char_cols(&mut locations);
        let cols: Vec<_> = locations
            .iter()
            .map(|l| (l.start_line, l.start_col, l.end_line, l.end_col))
            .collect();
        // `x` is character 3 (1-based) after one emoji, `y` character 11 after two. A file
        // that cannot be read keeps the server's columns.
        assert_eq!(cols, [(1, 3, 2, 11), (1, 4, 1, 5)]);

        // A file on disk is read for its columns, unless it is too large.
        let dir = std::env::temp_dir().join(format!("glcode-location-cols-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let small = dir.join("small.go");
        let large = dir.join("large.js");
        fs::write(&small, "😀 x\n").unwrap();
        fs::write(&large, "😀 x\n").unwrap();
        let file = fs::OpenOptions::new().write(true).open(&large).unwrap();
        file.set_len(MAX_LOCATION_FILE_BYTES + 1).unwrap();
        let mut locations: Vec<LspLocation> = [&small, &large]
            .map(|p| {
                let uri = path_to_file_uri(p);
                let range = r#""range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 4}}"#;
                parse_single_location(&parse_json(&format!(r#"{{"uri": "{uri}", {range}}}"#)).unwrap()).unwrap()
            })
            .into();
        shared.locations_to_char_cols(&mut locations);
        let starts: Vec<_> = locations.iter().map(|l| l.start_col).collect();
        assert_eq!(starts, [3, 4]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn utf16_columns_convert_to_char_columns() {
        let line = "let s = \"😀\"; x";
        // `x` is char column 13, but UTF-16 column 14 (the emoji is two code units).
        assert_eq!(utf16_to_char_col(line, 14), 13);
        assert_eq!(utf16_to_char_col(line, 0), 0);
        assert_eq!(nth_line("a\r\nbc\n", 1), Some("bc"));
    }
}

#[cfg(test)]
mod file_watcher_tests {
    use super::*;

    #[test]
    fn registered_watchers_match_paths_and_watch_kinds() {
        let options = parse_json(
            r#"{"watchers": [
                {"globPattern": "**/*.{go,mod,sum,work}"},
                {"globPattern": "/repo/docs/*.md", "kind": 4},
                {"globPattern": {"baseUri": "file:///work/%5Bapp%5D", "pattern": "**/*.rs"}},
                {"globPattern": {"baseUri": {"uri": "file:///lib", "name": "lib"}, "pattern": "*.py"}}
            ]}"#,
        )
        .unwrap();
        let watchers = parse_file_watchers(&options);
        assert_eq!(watchers.len(), 4);
        let watched = |path: &str, kind| {
            let change = WatchedFileChange {
                path: PathBuf::from(path),
                kind,
                language_id: String::new(),
            };
            watchers.iter().any(|w| w.matches(&change))
        };
        assert!(watched("/repo/main.go", FileChangeKind::Changed));
        assert!(watched("/repo/internal/go.sum", FileChangeKind::Created));
        assert!(!watched("/repo/src/main.rs", FileChangeKind::Changed));
        // Kind 4 reports deletions only, and `*` stays within one path segment.
        assert!(watched("/repo/docs/a.md", FileChangeKind::Deleted));
        assert!(!watched("/repo/docs/a.md", FileChangeKind::Changed));
        assert!(!watched("/repo/docs/sub/a.md", FileChangeKind::Deleted));
        // A relative pattern matches below its base only; glob characters in the base
        // directory's name (`[app]`) are taken literally.
        assert!(watched("/work/[app]/src/main.rs", FileChangeKind::Changed));
        assert!(!watched("/work/a/src/main.rs", FileChangeKind::Changed));
        assert!(watched("/lib/util.py", FileChangeKind::Changed));
        assert!(!watched("/lib/pkg/util.py", FileChangeKind::Changed));
    }

    #[cfg(windows)]
    #[test]
    fn registered_watchers_match_verbatim_paths() {
        let matches = |glob_pattern: &str| {
            let options = format!(r#"{{"watchers": [{{"globPattern": {glob_pattern}}}]}}"#);
            let watchers = parse_file_watchers(&parse_json(&options).unwrap());
            watchers[0].matches(&WatchedFileChange {
                path: PathBuf::from(r"\\?\C:\dev\app\go.mod"),
                kind: FileChangeKind::Changed,
                language_id: String::new(),
            })
        };
        assert!(matches(r#""C:/dev/app/*.mod""#));
        assert!(matches(
            r#"{"baseUri": "file:///c%3A/dev/app", "pattern": "go.mod"}"#
        ));
        assert!(!matches(
            r#"{"baseUri": "file:///C:/dev/other", "pattern": "go.mod"}"#
        ));
    }
}

#[cfg(test)]
mod writer_queue_tests {
    use super::*;

    #[test]
    fn a_server_that_leaves_its_input_unread_counts_as_stalled() {
        let (outgoing, _writer) = mpsc::channel();
        let queued = Arc::new(AtomicUsize::new(0));
        let shared = ClientShared::new(outgoing, Arc::clone(&queued));
        shared.send(&JsonValue::Null).unwrap();
        assert!(!shared.input_stalled.load(Ordering::SeqCst));

        queued.store(MAX_QUEUED_BYTES + 1, Ordering::SeqCst);
        assert!(shared.send(&JsonValue::Null).is_err());
        assert!(shared.input_stalled.load(Ordering::SeqCst));
        assert!(shared.alive.load(Ordering::SeqCst));
    }

    #[test]
    fn a_closed_server_input_marks_the_server_dead() {
        // The writer thread is gone: writing to the server failed.
        let (outgoing, writer) = mpsc::channel();
        drop(writer);
        let shared = ClientShared::new(outgoing, Arc::new(AtomicUsize::new(0)));
        let err = shared.send(&JsonValue::Null).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        assert!(!shared.alive.load(Ordering::SeqCst));
    }

    #[test]
    fn dropping_the_client_closes_the_server_input_after_queued_messages() {
        let (outgoing, writer) = mpsc::channel();
        let shared = ClientShared::new(outgoing, Arc::new(AtomicUsize::new(0)));
        shared.send(&JsonValue::Null).unwrap();
        // What `LspClient::drop` does: the writer gets what was queued, then the end.
        shared.outgoing.lock().unwrap().take();
        assert_eq!(writer.iter().count(), 1);
        assert!(shared.send(&JsonValue::Null).is_err());
    }
}
