//! The LSP client against a fake language server: `workspace/didChangeWatchedFiles`,
//! `didClose`, and servers that hang or start processes of their own.
//!
//! Cargo has no test-only binaries, so this test runs without libtest (`harness = false`)
//! and plays the server itself: the client starts this executable again with
//! [`FAKE_SERVER_ARG`]. The fake server logs every notification it receives and publishes
//! the whole log as diagnostics of [`LOG_URI`] after each one.

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use glcode_lsp::client::path_to_file_uri;
use glcode_lsp::json::{parse_json, JsonValue};
use glcode_lsp::{FileChangeKind, LspClient, LspServerSpec, WatchedFileChange};

const FAKE_SERVER_ARG: &str = "--fake-lsp-server";
/// Makes the fake server register file watchers the way gopls does (a plain pattern and a
/// relative one), and unregister them after the first `didChangeWatchedFiles`.
const REGISTER_ARG: &str = "--register-watchers";
/// Makes the fake server answer `initialize` and then stop reading its input for good.
const HANG_ARG: &str = "--hang";
/// Makes the fake server answer no request, but log a message for each one (busy, not hung).
const BUSY_ARG: &str = "--busy";
/// Makes the fake server start a child process and log its pid.
const WITH_CHILD_ARG: &str = "--with-child";
/// The fake server's child: sleeps, then exits.
const SLEEP_ARG: &str = "--sleep";
/// What `LspManager` starts `typescript-language-server` with.
const STDIO_ARG: &str = "--stdio";
const LOG_URI: &str = "file:///log";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let has = |flag: &str| args.iter().any(|a| a == flag);
    if has(SLEEP_ARG) {
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    if has(FAKE_SERVER_ARG) || has(STDIO_ARG) {
        fake_server(Mode {
            register: has(REGISTER_ARG),
            hang: has(HANG_ARG),
            busy: has(BUSY_ARG),
            with_child: has(WITH_CHILD_ARG),
        });
        return;
    }
    // A regression that blocks the client must fail the run, not hang it.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(120));
        eprintln!("fake_server: tests did not finish within 120 s");
        std::process::exit(1);
    });
    let tests: &[(&str, fn())] = &[
        (
            "watchers_filter_changes_until_unregistered",
            watchers_filter_changes_until_unregistered,
        ),
        (
            "did_close_reaches_server_after_file_was_deleted",
            did_close_reaches_server_after_file_was_deleted,
        ),
        (
            "hung_server_is_detected_without_blocking_the_client",
            hung_server_is_detected_without_blocking_the_client,
        ),
        (
            "busy_server_is_not_taken_for_hung",
            busy_server_is_not_taken_for_hung,
        ),
        (
            "positions_are_converted_to_and_from_utf16",
            positions_are_converted_to_and_from_utf16,
        ),
        // Needs a symlink to stand in for a case-insensitive filesystem on Linux.
        #[cfg(unix)]
        (
            "did_close_after_a_case_only_rename_closes_the_old_uri",
            did_close_after_a_case_only_rename_closes_the_old_uri,
        ),
        // Process groups exist on Unix only.
        #[cfg(unix)]
        (
            "stopping_the_client_stops_the_servers_children",
            stopping_the_client_stops_the_servers_children,
        ),
        // Needs a symlink to this executable.
        #[cfg(unix)]
        (
            "formatting_tells_no_changes_from_no_answer",
            formatting_tells_no_changes_from_no_answer,
        ),
    ];
    for (name, test) in tests {
        test();
        println!("test {name} ... ok");
    }
}

fn watchers_filter_changes_until_unregistered() {
    let dir = workspace("watchers");
    let mut client = start_fake_server(&dir, &[REGISTER_ARG]);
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
        received(&dir, "go.mod", 2),
        "unregistered".to_string(),
    ]);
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
    let mut client = start_fake_server(&dir, &[]);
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

fn hung_server_is_detected_without_blocking_the_client() {
    let dir = workspace("hang");
    let mut client = start_fake_server(&dir, &[HANG_ARG]);
    client.set_request_timeout(Duration::from_millis(200));
    let path = dir.join("main.go");
    std::fs::write(&path, "package main\n").unwrap();

    // The server no longer reads its input, so this fills the pipe; the caller must not wait.
    let started = Instant::now();
    client.did_change(&path, 2, &"x".repeat(4 << 20)).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "didChange blocked for {:?}",
        started.elapsed()
    );
    // Three requests in a row time out without a word from the server: it is hung.
    for _ in 0..2 {
        assert_timed_out(client.hover(&path, 1, 1));
        assert!(client.is_responsive());
    }
    assert_timed_out(client.hover(&path, 1, 1));
    assert!(!client.is_responsive());

    drop(client);
    let _ = std::fs::remove_dir_all(&dir);
}

fn busy_server_is_not_taken_for_hung() {
    let dir = workspace("busy");
    let mut client = start_fake_server(&dir, &[BUSY_ARG]);
    client.set_request_timeout(Duration::from_millis(200));
    let path = dir.join("main.go");
    std::fs::write(&path, "package main\n").unwrap();

    // Every request times out, but the server keeps talking: it is busy, not hung.
    for _ in 0..5 {
        assert_timed_out(client.hover(&path, 1, 1));
    }
    assert!(client.is_responsive());

    client.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// On a case-insensitive filesystem the old path of a case-only rename (`util.go` ->
/// `Util.go`) still resolves, to the new name.
#[cfg(unix)]
fn did_close_after_a_case_only_rename_closes_the_old_uri() {
    let dir = workspace("case-rename");
    let mut client = start_fake_server(&dir, &[]);
    let old = dir.join("util.go");
    let new = dir.join("Util.go");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let in_dir = dir.join("src/main.go");
    for file in [&old, &in_dir] {
        std::fs::write(file, "package main\n").unwrap();
        client
            .did_open_text(file, "go", 1, "package main\n")
            .unwrap();
    }
    // A renamed file, and a file in a renamed directory. A case-insensitive filesystem (macOS)
    // still finds the old names by itself; elsewhere a symlink stands in for that.
    for (from, to) in [(old.clone(), new), (dir.join("src"), dir.join("Src"))] {
        std::fs::rename(&from, &to).unwrap();
        if !from.exists() {
            std::os::unix::fs::symlink(&to, &from).unwrap();
        }
    }

    client.did_close(&old).unwrap();
    client.did_close(&in_dir).unwrap();
    let log = [
        "ready".to_string(),
        format!("open {}", path_to_file_uri(&old)),
        format!("open {}", path_to_file_uri(&in_dir)),
        format!("close {}", path_to_file_uri(&old)),
        format!("close {}", path_to_file_uri(&in_dir)),
    ];
    assert_eq!(wait_for_log(&mut client, log.len()), log);

    client.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// LSP columns count UTF-16 code units: an emoji is one character, but two units. Requests
/// send the caret's column in units, and the columns in answers come back as characters.
fn positions_are_converted_to_and_from_utf16() {
    let dir = workspace("utf16");
    let mut client = start_fake_server(&dir, &[]);
    let path = dir.join("main.go");
    let line = "\tprint(\"😀😀😀😀\"); ab(); cd()";
    let text = format!("package main\n\nfunc main() {{\n{line}\n}}\n");
    std::fs::write(&path, &text).unwrap();
    client.did_open_text(&path, "go", 1, &text).unwrap();
    // Not open in the client, like a definition in another package: its columns are
    // converted with the file on disk.
    std::fs::write(
        dir.join("other.go"),
        "package main\r\n\r\n/* 😀😀 */ var z = 1\r\n",
    )
    .unwrap();

    // The caret on `cd`: character 23 of line 4, 1-based; UTF-16 column 26, 0-based.
    let (line_no, col) = (4, 23);
    let file = path.as_path();
    client.hover(file, line_no, col).unwrap();
    let definition = client.goto_definition(file, line_no, col).unwrap();
    client.goto_type_definition(file, line_no, col).unwrap();
    client.goto_implementation(file, line_no, col).unwrap();
    let references = client.references(file, line_no, col, true).unwrap();
    client.completion(file, line_no, col).unwrap();
    client.signature_help(file, line_no, col).unwrap();
    let highlights = client.document_highlight(file, line_no, col).unwrap();
    let prepared = client.prepare_rename(file, line_no, col).unwrap().unwrap();
    client.rename_workspace(file, line_no, col, "ef").unwrap();

    // `z` in other.go: UTF-16 columns 15..16, characters 14..15 (1-based).
    let cols = |l: &glcode_lsp::LspLocation| (l.start_line, l.start_col, l.end_line, l.end_col);
    assert_eq!(
        definition.iter().map(cols).collect::<Vec<_>>(),
        [(3, 14, 3, 15)]
    );
    // `cd` in main.go: UTF-16 columns 26..28, characters 23..25 (1-based).
    assert_eq!(
        references.iter().map(cols).collect::<Vec<_>>(),
        [(3, 14, 3, 15), (4, 23, 4, 25)]
    );
    let h = &highlights[0];
    assert_eq!(
        (h.start_line, h.start_col, h.end_line, h.end_col),
        (4, 23, 4, 25)
    );
    let p = &prepared;
    assert_eq!(
        (p.start_line, p.start_col, p.end_line, p.end_col),
        (4, 23, 4, 25)
    );

    let at = r#""position":{"character":26,"line":3}"#;
    let log = [
        "ready".to_string(),
        format!("open {}", path_to_file_uri(&path)),
        format!("textDocument/hover {{{at}}}"),
        format!("textDocument/definition {{{at}}}"),
        format!("textDocument/typeDefinition {{{at}}}"),
        format!("textDocument/implementation {{{at}}}"),
        format!(r#"textDocument/references {{"context":{{"includeDeclaration":true}},{at}}}"#),
        format!("textDocument/completion {{{at}}}"),
        format!("textDocument/signatureHelp {{{at}}}"),
        format!("textDocument/documentHighlight {{{at}}}"),
        format!("textDocument/prepareRename {{{at}}}"),
        format!(r#"textDocument/rename {{"newName":"ef",{at}}}"#),
    ];
    assert_eq!(wait_for_log(&mut client, log.len()), log);

    client.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Like `typescript-language-server` with its `tsserver`: the server's own processes must not
/// outlive it, also when the server itself exits cleanly on `shutdown`/`exit`.
#[cfg(unix)]
fn stopping_the_client_stops_the_servers_children() {
    let dir = workspace("child");
    let mut client = start_fake_server(&dir, &[WITH_CHILD_ARG]);
    let log = wait_for_log(&mut client, 2);
    assert_eq!(log[1], "ready");
    let pid = log[0]
        .strip_prefix("child ")
        .expect("child pid")
        .to_string();
    let exists = |pid: &str| {
        Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    assert!(exists(&pid));

    client.shutdown().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while exists(&pid) {
        assert!(Instant::now() < deadline, "child {pid} outlived the server");
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
fn formatting_tells_no_changes_from_no_answer() {
    use glcode_lsp::LspManager;

    let dir = workspace("formatting");
    // `LspManager` looks servers up by name: put this executable into `PATH` as one of them.
    let server = dir.join("typescript-language-server");
    std::os::unix::fs::symlink(std::env::current_exe().unwrap(), server).unwrap();
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{path}", dir.display()));

    let mut manager = LspManager::new_with_cache_mode(dir.clone(), String::new(), true, true);
    manager.notify_open(&dir.join("a.ts"), "typescript", "");
    let format = |rel: &str| {
        let timeout = Duration::from_secs(10);
        manager.formatting_sync(&dir.join(rel), "typescript", 4, true, timeout)
    };
    assert_eq!(format("empty.ts"), Some(Vec::new()));
    assert_eq!(format("null.ts"), Some(Vec::new()));
    assert_eq!(format("error.ts"), None);

    drop(manager);
    let _ = std::fs::remove_dir_all(&dir);
}

fn assert_timed_out<T: std::fmt::Debug>(result: io::Result<T>) {
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::TimedOut);
}

fn workspace(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("glcode-watched-files-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn start_fake_server(dir: &Path, mode: &[&str]) -> LspClient {
    let mut args = vec![FAKE_SERVER_ARG.to_string()];
    args.extend(mode.iter().map(|arg| arg.to_string()));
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

struct Mode {
    register: bool,
    hang: bool,
    busy: bool,
    with_child: bool,
}

fn fake_server(mode: Mode) {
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
    let mut _child = None;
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
                if mode.hang {
                    // Alive, but never reads or answers anything again.
                    std::thread::sleep(Duration::from_secs(120));
                    return;
                }
            }
            ("initialized", None) => {
                if mode.with_child {
                    let child = Command::new(std::env::current_exe().unwrap())
                        .arg(SLEEP_ARG)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .unwrap();
                    log.push(format!("child {}", child.id()));
                    _child = Some(child);
                }
                // Like real servers: register only what the client announced it supports.
                let watched_files = capabilities
                    .get("workspace")
                    .and_then(|w| w.get("didChangeWatchedFiles"));
                let supports = |flag: &str| {
                    watched_files.and_then(|w| w.get(flag)) == Some(&JsonValue::Bool(true))
                };
                if !(mode.register && supports("dynamicRegistration")) {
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
            ("textDocument/formatting", Some(id)) => {
                let uri = text_document_uri(&msg);
                let answer = if uri.ends_with("empty.ts") {
                    ("result", JsonValue::Array(Vec::new()))
                } else if uri.ends_with("null.ts") {
                    ("result", JsonValue::Null)
                } else {
                    let error = [
                        ("code", JsonValue::Number(-32603.0)),
                        ("message", JsonValue::String("syntax error".into())),
                    ];
                    ("error", JsonValue::obj(error))
                };
                send(message(vec![("id", id), answer]));
            }
            // Busy: no answer, but a sign of life for every request.
            (method, Some(_)) if mode.busy && !method.is_empty() => send(message(vec![
                ("method", JsonValue::String("window/logMessage".into())),
                (
                    "params",
                    JsonValue::obj([
                        ("type", JsonValue::Number(4.0)),
                        ("message", JsonValue::String(format!("working on {method}"))),
                    ]),
                ),
            ])),
            // A request at a position: log its parameters (except the document) and answer
            // like `answer_at`.
            (method, Some(id)) if msg.get("params").and_then(|p| p.get("position")).is_some() => {
                let doc = text_document_uri(&msg);
                let mut params = msg.get("params").cloned().unwrap_or(JsonValue::Null);
                if let JsonValue::Object(map) = &mut params {
                    map.remove("textDocument");
                }
                log.push(format!("{method} {}", params.to_json_string()));
                send(publish_log(&log));
                let result = answer_at(method, &doc, &root_uri);
                send(message(vec![("id", id), ("result", result)]));
            }
            ("exit", None) => return,
            _ => {}
        }
    }
}

/// What the fake server finds at any position, in UTF-16 columns: `cd` on line 4 of the
/// requested document (26..28) and `z` on line 3 of `other.go` (15..16), both after emoji.
fn answer_at(method: &str, doc: &str, root_uri: &str) -> JsonValue {
    let range = |line: f64, from: f64, to: f64| {
        let pos = |character: f64| {
            JsonValue::obj([
                ("line", JsonValue::Number(line)),
                ("character", JsonValue::Number(character)),
            ])
        };
        JsonValue::obj([("start", pos(from)), ("end", pos(to))])
    };
    let location = |uri: String, range: JsonValue| {
        JsonValue::obj([("uri", JsonValue::String(uri)), ("range", range)])
    };
    let other = || {
        let uri = format!("{}/other.go", root_uri.trim_end_matches('/'));
        location(uri, range(2.0, 15.0, 16.0))
    };
    let cd = || range(3.0, 26.0, 28.0);
    match method {
        "textDocument/definition" => other(),
        "textDocument/references" => JsonValue::Array(vec![other(), location(doc.into(), cd())]),
        "textDocument/documentHighlight" => {
            JsonValue::Array(vec![JsonValue::obj([("range", cd())])])
        }
        "textDocument/prepareRename" => JsonValue::obj([
            ("range", cd()),
            ("placeholder", JsonValue::String("cd".into())),
        ]),
        _ => JsonValue::Null,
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
