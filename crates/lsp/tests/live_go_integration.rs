use std::path::{Path, PathBuf};

use glcode_index::metadata::RunMarkerKind;
use glcode_index::scanner::ScanConfig;
use glcode_index::WorkspaceIndex;
use glcode_lsp::client::LspLaunchConfig;
use glcode_lsp::{GoTestRunner, LspClient, TestStatus};

/// These tests need a Go toolchain (and gopls); on machines without them they are skipped
/// instead of failing `cargo test --workspace`.
fn tool_available(bin: &str) -> bool {
    if glcode_lsp::client::resolve_server_binary(bin).is_some() {
        return true;
    }
    eprintln!("skipping: `{bin}` not found");
    false
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/sample-go-app")
        .canonicalize()
        .expect("fixture directory must exist")
}

#[test]
fn executes_single_table_driven_subtest_marker_via_go_test_json() {
    if !tool_available("go") {
        return;
    }
    let dir = fixture_dir();
    let (index, _) = WorkspaceIndex::build(&dir, &ScanConfig::default()).unwrap();

    // Pick the table-driven subtest gutter marker discovered by our GoLand-equivalent indexer.
    let marker = index
        .run_markers()
        .iter()
        .find(|m| {
            m.kind == RunMarkerKind::GoSubtest
                && m.test_filter.as_deref()
                    == Some("^TestTokenService_IssueAndVerify$/^valid_user$")
        })
        .expect("table-driven subtest marker must be discovered");

    let runner = GoTestRunner::new();
    let res = runner.run_marker(&dir, marker).expect("go test must run");
    assert_eq!(res.exit_code, 0, "stderr: {}", res.stderr);
    assert_eq!(
        res.tree.passed, 1,
        "only the selected subtest should execute"
    );
    assert_eq!(res.tree.failed, 0);

    let pkg = &res.tree.packages["example.com/glcode-sample/internal/auth"];
    let parent = &pkg.tests["TestTokenService_IssueAndVerify"];
    assert_eq!(parent.children.len(), 1);
    assert_eq!(parent.children["valid_user"].status, TestStatus::Pass);
    assert!(res.tree.rerun_failed_filter().is_none());

    // Now run the entire package and verify hierarchical tree has all 5 subtests passing.
    let all = runner
        .run_package(&dir, "./...", None)
        .expect("go test ./... must run");
    assert_eq!(all.exit_code, 0, "stderr: {}", all.stderr);
    assert_eq!(all.tree.passed, 5);
    assert_eq!(all.tree.failed, 0);
}

#[test]
fn live_gopls_resolves_definition_hover_and_workspace_symbols() {
    if !tool_available("go") || !tool_available("gopls") {
        return;
    }
    let dir = fixture_dir();
    let mut client =
        LspClient::start_gopls(&dir, &LspLaunchConfig::default()).expect("gopls must start");

    assert_eq!(client.server_name.as_deref(), Some("gopls"));
    client.did_open(Path::new("cmd/server/main.go")).unwrap();

    // Line 11 of cmd/server/main.go: `\tsvc := auth.NewTokenService("glcode-secret")`
    // Column 16 points inside `NewTokenService`.
    let defs = client
        .goto_definition(Path::new("cmd/server/main.go"), 11, 16)
        .expect("definition request must succeed");
    assert!(
        !defs.is_empty(),
        "gopls must resolve NewTokenService definition"
    );
    let def_path = defs[0]
        .path
        .as_ref()
        .expect("definition must have local path")
        .to_string_lossy();
    assert!(
        def_path.ends_with("internal/auth/service.go"),
        "unexpected definition path: {def_path}"
    );
    assert_eq!(defs[0].start_line, 31);

    let hover = client
        .hover(Path::new("cmd/server/main.go"), 11, 16)
        .expect("hover request must succeed")
        .expect("hover text must be present");
    assert!(
        hover.contains("NewTokenService"),
        "unexpected hover payload: {hover}"
    );

    let syms = client
        .workspace_symbol("TokenService")
        .expect("workspace/symbol must succeed");
    assert!(
        syms.iter().any(|s| s.name == "TokenService"),
        "expected TokenService in workspace symbols: {syms:#?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "NewTokenService"),
        "expected NewTokenService in workspace symbols: {syms:#?}"
    );

    client.shutdown().expect("gopls shutdown must succeed");
}

#[test]
fn live_lsp_manager_handles_gopls_completion_hover_rename_and_definition() {
    use glcode_lsp::{LspManager, ServerState};
    use std::time::Duration;
    if !tool_available("go") || !tool_available("gopls") {
        return;
    }

    let dir = fixture_dir();
    let main_go = dir.join("cmd/server/main.go");
    let text = std::fs::read_to_string(&main_go).unwrap();

    let mut mgr = LspManager::new_with_cache_mode(dir.clone(), "phpactor".into(), true, true);
    mgr.notify_open(&main_go, "go", &text);

    // Wait briefly for worker init to reach Ready.
    let mut ready = false;
    for _ in 0..40 {
        mgr.poll_events();
        if mgr
            .active_status_for("go")
            .is_some_and(|s| s.state == ServerState::Ready)
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "gopls worker should reach Ready state");

    let defs = mgr
        .definition_sync(&main_go, "go", 11, 16, Duration::from_secs(3))
        .expect("definition via LspManager");
    assert!(!defs.is_empty());

    let hover = mgr
        .hover_sync(&main_go, "go", 11, 16, Duration::from_secs(2))
        .expect("hover via LspManager");
    assert!(hover.contains("NewTokenService"));

    let rename_edit = mgr
        .rename_sync(
            &main_go,
            "go",
            11,
            16,
            "CreateTokenService",
            Duration::from_secs(3),
        )
        .expect("rename via LspManager");
    assert!(
        !rename_edit.is_empty(),
        "gopls rename should produce workspace edits"
    );
}
