//! `workspace/didChangeWatchedFiles` and `didClose` against a fake language server.
//!
//! Cargo has no test-only binaries, so this test runs without libtest (`harness = false`)
//! and plays the server itself: the client starts this executable again with
//! [`FAKE_SERVER_ARG`]. The fake server logs every notification it receives and publishes
//! the whole log as diagnostics of [`LOG_URI`] after each one.

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use glcode_lsp::client::path_to_file_uri;
use glcode_lsp::json::{parse_json, JsonValue};
use glcode_lsp::{FileChangeKind, LspClient, LspServerSpec, WatchedFileChange};

const FAKE_SERVER_ARG: &str = "--fake-lsp-server";
/// Makes the fake server register file watchers the way gopls does (a plain pattern and a
/// relative one), and unregister them after the first `didChangeWatchedFiles`.
const REGISTER_ARG: &str = "--register-watchers";
const LOG_URI: &str = "file:///log";

fn main() {
    if std::env::args().any(|a| a == FAKE_SERVER_ARG) {
        fake_server(std::env::args().any(|a| a == REGISTER_ARG));
        return;
    }
    let tests: [(&str, fn()); 2] = [
        (
            "watchers_filter_changes_until_unregistered",
            watchers_filter_changes_until_unregistered,
        ),
        (
            "did_close_reaches_server_after_file_was_deleted",
            did_close_reaches_server_after_file_was_deleted,
        ),
    ];
    for (name, test) in tests {
        test();
        println!("test {name} ... ok");
    }
}

fn watchers_filter_changes_until_unregistered() {
    let dir = workspace("watchers");
    let mut client = start_fake_server(&dir, true);
    let mut log = vec!["registered".to_string()];
    assert_eq!(wait_for_log(&mut client, log.len()), log);

    client
        .did_change_watched_files(&[
            change(&dir, "util.go", FileChangeKind::Changed),
            change(&dir, "new.go", FileChangeKind::Created),
            change(&dir, "old.go", FileChangeKind::Deleted),
            change(&dir, "README.md", FileChangeKind::Changed),
            change(&dir, "go.mod", FileChangeKind::Changed),
            change(&dir, "sub/go.mod", FileChangeKind::Changed),
        ])
        .unwrap();
    // `**/*.go` matches anywhere; the relative pattern `go.mod` only at its base.
    log.extend([
        received(&dir, "util.go", 2),
        received(&dir, "new.go", 1),
        received(&dir, "old.go", 3),
    ]);
    // The base of a relative pattern comes back from the server as a URI, and file URIs do not
    // map back to paths on Windows yet (#23), so that watcher cannot match there.
    if !cfg!(windows) {
        log.push(received(&dir, "go.mod", 2));
    }
    log.push("unregistered".to_string());
    assert_eq!(wait_for_log(&mut client, log.len()), log);

    // Without watchers the server gets the files of its languages (`go`) and nothing else.
    client
        .did_change_watched_files(&[change(&dir, "a.md", FileChangeKind::Changed)])
        .unwrap();
    client
        .did_change_watched_files(&[
            change(&dir, "go.mod", FileChangeKind::Changed),
            change(&dir, "util.go", FileChangeKind::Changed),
            change(&dir, "style.css", FileChangeKind::Deleted),
        ])
        .unwrap();
    log.push(received(&dir, "util.go", 2));
    assert_eq!(wait_for_log(&mut client, log.len()), log);

    client.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

fn did_close_reaches_server_after_file_was_deleted() {
    let dir = workspace("close");
    let mut client = start_fake_server(&dir, false);
    let mut log = vec!["ready".to_string()];
    assert_eq!(wait_for_log(&mut client, log.len()), log);

    let path = dir.join("gone.go");
    std::fs::write(&path, "package main\n").unwrap();
    client
        .did_open_text(&path, "go", 1, "package main\n")
        .unwrap();
    std::fs::remove_file(&path).unwrap();
    client.did_close(&path).unwrap();
    let uri = path_to_file_uri(&path);
    log.extend([format!("open {uri}"), format!("close {uri}")]);
    assert_eq!(wait_for_log(&mut client, log.len()), log);

    client.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

fn workspace(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("glcode-watched-files-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn start_fake_server(dir: &Path, register: bool) -> LspClient {
    let mut args = vec![FAKE_SERVER_ARG.to_string()];
    if register {
        args.push(REGISTER_ARG.to_string());
    }
    let spec = LspServerSpec {
        id: "fake".into(),
        display_name: "fake".into(),
        binary: std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        args,
        languages: vec!["go".into()],
        priority: 100,
        license: "MIT".into(),
        sha256_checksum: None,
    };
    LspClient::start_server(dir, &spec, false).expect("fake server starts")
}

fn change(dir: &Path, rel: &str, kind: FileChangeKind) -> WatchedFileChange {
    let language_id = match rel.rsplit('.').next() {
        Some("go") => "go",
        Some("css") => "css",
        _ => "",
    };
    WatchedFileChange {
        path: dir.join(rel),
        kind,
        language_id: language_id.into(),
    }
}

fn received(dir: &Path, rel: &str, change_type: u8) -> String {
    format!("{change_type} {}", path_to_file_uri(&dir.join(rel)))
}

/// The fake server's log once it holds at least `len` entries.
fn wait_for_log(client: &mut LspClient, len: usize) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut log = Vec::new();
    loop {
        if let Some(published) = client
            .take_diagnostics()
            .into_iter()
            .find(|p| p.uri == LOG_URI)
        {
            log = published
                .diagnostics
                .into_iter()
                .map(|d| d.message)
                .collect();
        }
        if log.len() >= len {
            return log;
        }
        assert!(Instant::now() < deadline, "server log so far: {log:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------------------------------
// Fake server
// ---------------------------------------------------------------------------------------

fn fake_server(register: bool) {
    let mut stdin = BufReader::new(io::stdin().lock());
    let mut stdout = io::stdout().lock();
    let mut send = |msg: JsonValue| {
        let body = msg.to_json_string();
        write!(stdout, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        stdout.flush().unwrap();
    };
    let message = |fields: Vec<(&'static str, JsonValue)>| {
        let mut all = vec![("jsonrpc", JsonValue::String("2.0".into()))];
        all.extend(fields);
        JsonValue::obj(all)
    };
    let publish_log = |log: &[String]| {
        let pos = JsonValue::obj([
            ("line", JsonValue::Number(0.0)),
            ("character", JsonValue::Number(0.0)),
        ]);
        let range = JsonValue::obj([("start", pos.clone()), ("end", pos)]);
        let diagnostics = log
            .iter()
            .map(|entry| {
                JsonValue::obj([
                    ("range", range.clone()),
                    ("message", JsonValue::String(entry.clone())),
                ])
            })
            .collect();
        message(vec![
            (
                "method",
                JsonValue::String("textDocument/publishDiagnostics".into()),
            ),
            (
                "params",
                JsonValue::obj([
                    ("uri", JsonValue::String(LOG_URI.into())),
                    ("diagnostics", JsonValue::Array(diagnostics)),
                ]),
            ),
        ])
    };
    let text_document_uri = |msg: &JsonValue| {
        msg.get("params")
            .and_then(|p| p.get("textDocument"))
            .and_then(|d| d.get("uri"))
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string()
    };

    let mut log: Vec<String> = Vec::new();
    let mut capabilities = JsonValue::Null;
    let mut root_uri = String::new();
    let mut registered = false;
    while let Some(msg) = read_message(&mut stdin) {
        let method = msg.get("method").and_then(JsonValue::as_str).unwrap_or("");
        let id = msg.get("id").cloned();
        match (method, id) {
            ("initialize", Some(id)) => {
                let params = msg.get("params");
                capabilities = params
                    .and_then(|p| p.get("capabilities"))
                    .cloned()
                    .unwrap_or(JsonValue::Null);
                root_uri = params
                    .and_then(|p| p.get("rootUri"))
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                send(message(vec![
                    ("id", id),
                    (
                        "result",
                        JsonValue::obj([("capabilities", JsonValue::obj([]))]),
                    ),
                ]));
            }
            ("initialized", None) => {
                // Like real servers: register only what the client announced it supports.
                let watched_files = capabilities
                    .get("workspace")
                    .and_then(|w| w.get("didChangeWatchedFiles"));
                let supports = |flag: &str| {
                    watched_files.and_then(|w| w.get(flag)) == Some(&JsonValue::Bool(true))
                };
                if !(register && supports("dynamicRegistration")) {
                    log.push("ready".into());
                    send(publish_log(&log));
                    continue;
                }
                let mut watchers = vec![JsonValue::obj([(
                    "globPattern",
                    JsonValue::String("**/*.go".into()),
                )])];
                if supports("relativePatternSupport") {
                    watchers.push(JsonValue::obj([(
                        "globPattern",
                        JsonValue::obj([
                            ("baseUri", JsonValue::String(root_uri.clone())),
                            ("pattern", JsonValue::String("go.mod".into())),
                        ]),
                    )]));
                }
                let registration = JsonValue::obj([
                    ("id", JsonValue::String("watchers".into())),
                    (
                        "method",
                        JsonValue::String("workspace/didChangeWatchedFiles".into()),
                    ),
                    (
                        "registerOptions",
                        JsonValue::obj([("watchers", JsonValue::Array(watchers))]),
                    ),
                ]);
                send(message(vec![
                    ("id", JsonValue::String("register".into())),
                    (
                        "method",
                        JsonValue::String("client/registerCapability".into()),
                    ),
                    (
                        "params",
                        JsonValue::obj([("registrations", JsonValue::Array(vec![registration]))]),
                    ),
                ]));
            }
            // The client acknowledged a registration request.
            ("", Some(id)) => {
                match id.as_str() {
                    Some("register") => {
                        registered = true;
                        log.push("registered".into());
                    }
                    Some("unregister") => log.push("unregistered".into()),
                    _ => continue,
                }
                send(publish_log(&log));
            }
            ("workspace/didChangeWatchedFiles", None) => {
                let changes = msg
                    .get("params")
                    .and_then(|p| p.get("changes"))
                    .and_then(JsonValue::as_array)
                    .unwrap_or_default();
                for c in changes {
                    let change_type = c.get("type").and_then(JsonValue::as_i64).unwrap_or(0);
                    let uri = c.get("uri").and_then(JsonValue::as_str).unwrap_or("");
                    log.push(format!("{change_type} {uri}"));
                }
                send(publish_log(&log));
                if std::mem::take(&mut registered) {
                    let unregistration = JsonValue::obj([
                        ("id", JsonValue::String("watchers".into())),
                        (
                            "method",
                            JsonValue::String("workspace/didChangeWatchedFiles".into()),
                        ),
                    ]);
                    send(message(vec![
                        ("id", JsonValue::String("unregister".into())),
                        (
                            "method",
                            JsonValue::String("client/unregisterCapability".into()),
                        ),
                        (
                            "params",
                            JsonValue::obj([(
                                "unregisterations",
                                JsonValue::Array(vec![unregistration]),
                            )]),
                        ),
                    ]));
                }
            }
            ("textDocument/didOpen", None) => {
                log.push(format!("open {}", text_document_uri(&msg)));
                send(publish_log(&log));
            }
            ("textDocument/didClose", None) => {
                log.push(format!("close {}", text_document_uri(&msg)));
                send(publish_log(&log));
            }
            ("shutdown", Some(id)) => send(message(vec![("id", id), ("result", JsonValue::Null)])),
            ("exit", None) => return,
            _ => {}
        }
    }
}

fn read_message(stdin: &mut impl BufRead) -> Option<JsonValue> {
    let mut len = None;
    loop {
        let mut line = String::new();
        if stdin.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("Content-Length:") {
            len = value.trim().parse().ok();
        }
    }
    let mut body = vec![0; len?];
    stdin.read_exact(&mut body).ok()?;
    parse_json(&String::from_utf8(body).ok()?).ok()
}
