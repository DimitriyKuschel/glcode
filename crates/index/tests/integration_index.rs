use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use glcode_index::metadata::{render_run_config_toml, RunMarkerKind};
use glcode_index::scanner::{ScanConfig, ScanWarning};
use glcode_index::search::{IndexState, SearchScope};
use glcode_index::symbols::SymbolKind;
use glcode_index::trigram::FindOptions;
use glcode_index::WorkspaceIndex;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/sample-go-app")
        .canonicalize()
        .expect("fixture directory must exist")
}

struct TempWorkspace {
    dir: PathBuf,
    locked_dirs: Vec<PathBuf>,
}

impl TempWorkspace {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("glcode-it-{tag}-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self {
            dir,
            locked_dirs: Vec::new(),
        }
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.dir.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, content).unwrap();
    }

    #[cfg(unix)]
    fn create_unreadable_dir(&mut self, rel: &str) {
        use std::os::unix::fs::PermissionsExt;
        let p = self.dir.join(rel);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("secret.dat"), "pgdata").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
        self.locked_dirs.push(p);
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in &self.locked_dirs {
                let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o755));
            }
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn indexes_sample_go_fixture_symbols_markers_and_search_everywhere() {
    let (index, report) = WorkspaceIndex::build(&fixture_dir(), &ScanConfig::default()).unwrap();
    assert_eq!(report.total_files, 4);
    assert_eq!(index.metadata().go_modules.len(), 1);
    assert_eq!(
        index.metadata().go_modules[0].module_path,
        "example.com/glcode-sample"
    );

    // Check extracted stub symbols (struct, interface, receiver method, const, var, test, bench).
    let has_sym = |name: &str, kind: SymbolKind| {
        index
            .symbols()
            .iter()
            .any(|s| s.name == name && s.kind == kind)
    };
    assert!(has_sym("Authenticator", SymbolKind::Interface));
    assert!(has_sym("TokenService", SymbolKind::Struct));
    assert!(has_sym("NewTokenService", SymbolKind::Function));
    assert!(has_sym("IssueToken", SymbolKind::Method));
    assert!(has_sym("VerifyToken", SymbolKind::Method));
    assert!(has_sym("TokenPrefix", SymbolKind::Constant));
    assert!(has_sym("ErrInvalidToken", SymbolKind::Variable));
    assert!(has_sym("TestTokenService_IssueAndVerify", SymbolKind::Test));
    assert!(has_sym("BenchmarkIssueToken", SymbolKind::Benchmark));

    // Check GoLand-style gutter Run Line Markers (1 main + 2 tests + 1 bench + 5 subtests = 9).
    let markers = index.run_markers();
    assert_eq!(markers.len(), 9, "markers: {markers:#?}");
    assert!(markers.iter().any(|m| m.kind == RunMarkerKind::GoMain));
    let subtests: Vec<&str> = markers
        .iter()
        .filter(|m| m.kind == RunMarkerKind::GoSubtest)
        .filter_map(|m| m.test_filter.as_deref())
        .collect();
    assert!(subtests.contains(&"^TestTokenService_IssueAndVerify$/^valid_user$"));
    assert!(subtests.contains(&"^TestTokenService_IssueAndVerify$/^trimmed_user$"));
    assert!(subtests.contains(&"^TestTokenService_IssueAndVerify$/^empty_user$"));
    assert!(subtests.contains(&"^TestTokenService_VerifyInvalid$/^missing_prefix$"));
    assert!(subtests.contains(&"^TestTokenService_VerifyInvalid$/^wrong_secret$"));

    // Verify .glcode/run/*.toml generation.
    let toml = render_run_config_toml(&markers[0]);
    assert!(toml.contains("program = \"go\""));
    assert!(toml.contains("args = ["));

    // Search Everywhere Smart Mode: CamelHump acronym lookup.
    let resp = index.search_everywhere("NTS", SearchScope::Symbols, IndexState::Smart, 10);
    assert_eq!(resp.hits[0].title, "NewTokenService");

    let type_resp = index.search_everywhere("TS", SearchScope::Types, IndexState::Smart, 10);
    assert_eq!(type_resp.hits[0].title, "TokenService");

    // Search Everywhere Dumb Mode: Files, Actions, and Text remain responsive while smart providers report skipped.
    let dumb = index.search_everywhere("service", SearchScope::All, IndexState::Dumb, 10);
    assert!(dumb.skipped_smart_providers.iter().any(|s| s == "symbols"));
    assert!(dumb.skipped_smart_providers.iter().any(|s| s == "types"));
    assert!(dumb.hits.iter().any(|h| h.provider == "files"));

    // Trigram Find in Files prunes unrelated files.
    let find = index.find_in_files("ErrInvalidToken", &FindOptions::default());
    assert!(find.used_trigrams);
    assert_eq!(find.candidate_files, 1);
    assert!(!find.matches.is_empty());
}

#[test]
fn persists_binary_cache_and_performs_incremental_refresh() {
    let ws = TempWorkspace::new("incremental");
    ws.write("go.mod", "module example.com/inc\n\ngo 1.24\n");
    ws.write("a.go", "package main\nfunc Alpha() {}\n");
    ws.write("b.go", "package main\nfunc Beta() {}\n");

    let cfg = ScanConfig::default();
    let cache_path = ws.dir.join(".glcode/index.bin");

    let (idx1, rep1) = WorkspaceIndex::build(&ws.dir, &cfg).unwrap();
    assert_eq!(rep1.indexed_files, 3);
    assert_eq!(rep1.reused_unchanged_files, 0);
    idx1.save_cache(&cache_path).unwrap();

    // Reload from binary cache with 0 changes on disk -> 100% reused.
    let (mut idx2, rep2) = WorkspaceIndex::open_or_build(&ws.dir, &cache_path, &cfg).unwrap();
    assert_eq!(rep2.indexed_files, 0);
    assert_eq!(rep2.reused_unchanged_files, 3);
    assert!(idx2.symbols().iter().any(|s| s.name == "Alpha"));
    assert!(idx2.symbols().iter().any(|s| s.name == "Beta"));

    // Modify one file -> only 1 file re-indexed, 2 reused.
    ws.write("a.go", "package main\nfunc AlphaRenamed() {}\n");
    let rep3 = idx2.refresh(&cfg).unwrap();
    assert_eq!(rep3.indexed_files, 1);
    assert_eq!(rep3.reused_unchanged_files, 2);
    assert!(!idx2.symbols().iter().any(|s| s.name == "Alpha"));
    assert!(idx2.symbols().iter().any(|s| s.name == "AlphaRenamed"));
    assert!(
        idx2.find_in_files("AlphaRenamed", &FindOptions::default())
            .matches
            .len()
            == 1
    );

    // Delete b.go -> cleanly evicted from both symbol & trigram indexes.
    fs::remove_file(ws.dir.join("b.go")).unwrap();
    let rep4 = idx2.refresh(&cfg).unwrap();
    assert_eq!(rep4.removed_files, 1);
    assert!(!idx2.symbols().iter().any(|s| s.name == "Beta"));
    assert!(idx2
        .find_in_files("Beta", &FindOptions::default())
        .matches
        .is_empty());
}

#[test]
fn respects_large_file_limit_gitignore_and_unreadable_directories() {
    let mut ws = TempWorkspace::new("resilience");
    ws.write(".gitignore", "*.ignored\nignored_dir/\n");
    ws.write("ok.go", "package main\nfunc Healthy() {}\n");
    ws.write("skip.ignored", "func ShouldNotIndex() {}\n");
    ws.write("ignored_dir/deep.go", "package ignored\nfunc Nope() {}\n");
    // Write a 2048-byte file and test with a 1024-byte threshold (simulates the >10 MiB rule).
    ws.write("huge.log", &"x".repeat(2048));

    #[cfg(unix)]
    ws.create_unreadable_dir("pgdata_volume");

    let cfg = ScanConfig {
        max_file_bytes: 1024,
        ..ScanConfig::default()
    };
    let (index, report) = WorkspaceIndex::build(&ws.dir, &cfg).unwrap();

    // Healthy Go file indexed; ignored files excluded; large log skipped.
    assert!(index.symbols().iter().any(|s| s.name == "Healthy"));
    assert!(!index.symbols().iter().any(|s| s.name == "ShouldNotIndex"));
    assert!(!index.symbols().iter().any(|s| s.name == "Nope"));
    assert_eq!(report.skipped_large_files, 1);
    assert!(report.warnings.iter().any(|w| matches!(
        w,
        ScanWarning::SkippedLargeFile { rel_path, .. } if rel_path == "huge.log"
    )));

    // Unreadable directory skipped silently with exactly one warning entry (when running non-root).
    #[cfg(unix)]
    {
        let is_root = fs::read_dir(ws.dir.join("pgdata_volume")).is_ok();
        if !is_root {
            assert_eq!(report.skipped_unreadable_dirs, 1);
            let unreadable_warnings = report
                .warnings
                .iter()
                .filter(|w| matches!(w, ScanWarning::UnreadableDirectory { .. }))
                .count();
            assert_eq!(unreadable_warnings, 1);
        }
    }
}

#[test]
fn supports_regex_replace_compose_volume_excludes_and_framework_endpoints() {
    use glcode_index::replace::{apply_replace_preview, FindInFilesQuery};

    let ws = TempWorkspace::new("polyglot");
    ws.write(
        "compose.yaml",
        "services:\n  db:\n    image: postgres:16\n    volumes:\n      - ./pgdata:/var/lib/postgresql/data\n",
    );
    ws.write("pgdata/PG_VERSION", "16\n");
    ws.write(
        "app/Config/Routes.php",
        "<?php\n// TODO: add rate limit\n$routes->get('v1/orders', 'Orders::index');\n",
    );
    ws.write(
        "swoole_srv.php",
        "<?php\n$s = new Swoole\\Http\\Server('0.0.0.0', 9501);\n$s->on('request', function($req, $res) {\n  sleep(2);\n});\n",
    );
    ws.write("src/lib.rs", "#[test]\nfn check_old_api() {}\n");

    let cfg = ScanConfig::default();
    let (mut index, _) = WorkspaceIndex::build(&ws.dir, &cfg).unwrap();

    // Docker Compose bind-mount volume `./pgdata` is auto-excluded.
    assert!(!index
        .files()
        .iter()
        .any(|f| f.rel_path.starts_with("pgdata/")));
    // Endpoints + Swoole inspections + Rust #[test] marker discovered.
    assert!(index
        .metadata()
        .endpoints
        .iter()
        .any(|e| e.path == "/v1/orders"));
    assert!(index
        .metadata()
        .framework_inspections
        .iter()
        .any(|i| i.code == "SWOOLE001"));
    assert!(index
        .run_markers()
        .iter()
        .any(|m| m.kind == RunMarkerKind::RustTest));
    assert!(index
        .run_markers()
        .iter()
        .any(|m| m.kind == RunMarkerKind::SwooleServer));
    assert_eq!(index.todos().len(), 1);

    // Regex Find & Replace in Files with preview + atomic apply.
    let q = FindInFilesQuery {
        pattern: r"old_(\w+)".into(),
        is_regex: true,
        include_glob: Some("*.rs".into()),
        ..Default::default()
    };
    let found = index.find_advanced(&q).unwrap();
    assert_eq!(found.matches.len(), 1);
    let preview = index.preview_replace(&q, "new_$1").unwrap();
    assert_eq!(preview.files_affected, 1);
    assert_eq!(preview.total_replacements, 1);
    apply_replace_preview(&ws.dir, &preview).unwrap();
    let updated = fs::read_to_string(ws.dir.join("src/lib.rs")).unwrap();
    assert!(updated.contains("check_new_api"));

    // A file edited after the preview must not be overwritten with stale text.
    ws.write("src/lib.rs", "pub fn check_old_thing() {}\r\n");
    index.refresh(&cfg).unwrap();
    let preview = index.preview_replace(&q, "new_$1").unwrap();
    ws.write(
        "src/lib.rs",
        "pub fn check_old_thing() {}\r\n// edited meanwhile\r\n",
    );
    assert!(apply_replace_preview(&ws.dir, &preview).is_err());
    assert!(fs::read_to_string(ws.dir.join("src/lib.rs"))
        .unwrap()
        .contains("edited meanwhile"));
    // Re-running keeps CRLF line endings.
    let preview = index.preview_replace(&q, "new_$1").unwrap();
    apply_replace_preview(&ws.dir, &preview).unwrap();
    assert_eq!(
        fs::read_to_string(ws.dir.join("src/lib.rs")).unwrap(),
        "pub fn check_new_thing() {}\r\n// edited meanwhile\r\n"
    );
}

#[test]
fn watcher_apply_delta_updates_files_symbols_empty_dirs_and_gitignore() {
    use glcode_index::watcher::WorkspaceWatcher;
    use std::time::Duration;

    let ws = TempWorkspace::new("delta");
    ws.write("src/a.rs", "pub fn alpha_fn() {}\n");

    let cfg = ScanConfig::default();
    let (mut index, _) = WorkspaceIndex::build(&ws.dir, &cfg).unwrap();
    let mut watcher = WorkspaceWatcher::with_config(ws.dir.clone(), Duration::ZERO, &cfg);
    assert!(watcher.poll_now(&cfg).is_empty());

    // External file creation + empty directory creation.
    ws.write("src/b.rs", "pub fn beta_fn() {}\n");
    fs::create_dir_all(ws.dir.join("assets/empty_sub")).unwrap();
    let d1 = watcher.poll_now(&cfg);
    assert_eq!(d1.created, vec!["src/b.rs"]);
    assert!(d1.dirs_changed());

    let rep1 = index.apply_delta(&d1, &cfg).unwrap();
    assert_eq!(rep1.indexed_files, 1);
    assert!(index.files().iter().any(|f| f.rel_path == "src/b.rs"));
    assert!(index.symbols().iter().any(|s| s.name == "beta_fn"));
    assert!(index.empty_dirs().iter().any(|d| d == "assets/empty_sub"));

    // External modification of existing file.
    ws.write("src/a.rs", "pub fn alpha_renamed() {}\n");
    let d2 = watcher.poll_now(&cfg);
    assert_eq!(d2.modified, vec!["src/a.rs"]);
    let rep2 = index.apply_delta(&d2, &cfg).unwrap();
    assert_eq!(rep2.indexed_files, 1);
    assert!(!index.symbols().iter().any(|s| s.name == "alpha_fn"));
    assert!(index.symbols().iter().any(|s| s.name == "alpha_renamed"));

    // Updating .gitignore falls back to full refresh and evicts newly ignored files.
    ws.write(".gitignore", "src/b.rs\n");
    let d3 = watcher.poll_now(&cfg);
    let rep3 = index.apply_delta(&d3, &cfg).unwrap();
    assert_eq!(rep3.removed_files, 1);
    assert!(!index.files().iter().any(|f| f.rel_path == "src/b.rs"));

    // Deleting empty dir removes it from empty_dirs.
    fs::remove_dir_all(ws.dir.join("assets")).unwrap();
    let d4 = watcher.poll_now(&cfg);
    assert!(d4.dirs_changed());
    index.apply_delta(&d4, &cfg).unwrap();
    assert!(!index.empty_dirs().iter().any(|d| d == "assets/empty_sub"));
}

#[test]
fn compose_source_mounts_stay_indexed_and_data_volumes_are_excluded_by_path() {
    let ws = TempWorkspace::new("compose-mounts");
    ws.write(
        "compose.yaml",
        "services:\n  app:\n    volumes:\n      - ./src:/var/www/html/src\n      - ./app:/app\n  db:\n    volumes:\n      - ./pgdata:/var/lib/postgresql/data\n",
    );
    ws.write("src/main.go", "package main\nfunc Main() {}\n");
    ws.write("frontend/src/app.ts", "export function front() {}\n");
    ws.write("app/x.py", "def x(): pass\n");
    ws.write("pgdata/base/1.dat", "binaryish\n");
    ws.write("tools/pgdata/keep.go", "package tools\n");
    let (index, _) = WorkspaceIndex::build(&ws.dir, &ScanConfig::default()).unwrap();
    let files: Vec<&str> = index.files().iter().map(|f| f.rel_path.as_str()).collect();
    for kept in [
        "src/main.go",
        "frontend/src/app.ts",
        "app/x.py",
        "tools/pgdata/keep.go",
    ] {
        assert!(files.contains(&kept), "{kept} missing from {files:?}");
    }
    assert!(!files.iter().any(|f| f.starts_with("pgdata/")), "{files:?}");
}

/// A cache written by a different analyzer (an older GLCode, or a format-2 cache without a
/// fingerprint) still opens instantly, but the next refresh re-extracts every file instead of
/// trusting cached symbols that a fixed extractor would no longer produce.
#[test]
fn cache_from_another_analyzer_is_reparsed_not_trusted() {
    let ws = TempWorkspace::new("analyzer-fp");
    ws.write("go.mod", "module example.com/fp\n\ngo 1.22\n");
    ws.write("a.go", "package main\nfunc Alpha() {}\n");
    ws.write("b.go", "package main\nfunc Beta() {}\n");
    let cfg = ScanConfig::default();
    let cache_path = ws.dir.join(".glcode/index.bin");
    let (idx, _) = WorkspaceIndex::build(&ws.dir, &cfg).unwrap();
    idx.save_cache(&cache_path).unwrap();
    // Leave the racy-clean window so stat-unchanged files would normally be reused.
    std::thread::sleep(std::time::Duration::from_millis(2100));

    let (_, same) = WorkspaceIndex::open_or_build(&ws.dir, &cache_path, &cfg).unwrap();
    assert_eq!(same.indexed_files, 0, "same analyzer: everything reused");

    // Header: "GLCX", u16 version, u32 length, fingerprint (16 hex digits).
    let mut raw = fs::read(&cache_path).unwrap();
    let fp_at = 4 + 2 + 4;
    raw[fp_at] = if raw[fp_at] == b'0' { b'1' } else { b'0' };
    fs::write(&cache_path, &raw).unwrap();
    let (cached, _) = WorkspaceIndex::open_cached(&ws.dir, &cache_path).unwrap();
    assert!(
        cached.symbols().iter().any(|s| s.name == "Alpha"),
        "instant open keeps data"
    );
    let (idx, rep) = WorkspaceIndex::open_or_build(&ws.dir, &cache_path, &cfg).unwrap();
    assert_eq!(
        rep.indexed_files, 3,
        "other analyzer: every file re-extracted"
    );
    assert!(idx.symbols().iter().any(|s| s.name == "Beta"));

    // Format 2: the same layout without the fingerprint.
    let mut v2 = raw[..4].to_vec();
    v2.extend_from_slice(&2u16.to_le_bytes());
    v2.extend_from_slice(&raw[fp_at + 16..]);
    fs::write(&cache_path, &v2).unwrap();
    let (idx, rep) = WorkspaceIndex::open_or_build(&ws.dir, &cache_path, &cfg).unwrap();
    assert_eq!(rep.indexed_files, 3);
    assert!(idx.symbols().iter().any(|s| s.name == "Alpha"));
}

/// Temp files are private per process, and ones left by dead writers are cleaned up.
#[test]
fn cache_writes_use_private_temp_files_and_clean_stale_ones() {
    let ws = TempWorkspace::new("cache-tmp");
    ws.write("a.go", "package main\nfunc Alpha() {}\n");
    let cfg = ScanConfig::default();
    let glc = ws.dir.join(".glcode");
    fs::create_dir_all(&glc).unwrap();
    // The old shared name and one from a pid above Linux's pid_max (never alive).
    fs::write(glc.join("index.bin.tmp"), "junk").unwrap();
    fs::write(glc.join("index.bin.4294967.0.tmp"), "junk").unwrap();
    fs::write(glc.join("index.bin.notes"), "unrelated").unwrap();
    let (idx, _) = WorkspaceIndex::build(&ws.dir, &cfg).unwrap();
    idx.save_cache(&glc.join("index.bin")).unwrap();
    let mut names: Vec<String> = fs::read_dir(&glc)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    #[cfg(target_os = "linux")]
    assert_eq!(names, vec!["index.bin", "index.bin.notes"]);
    #[cfg(not(target_os = "linux"))]
    assert!(names.contains(&"index.bin".to_string()));
}
