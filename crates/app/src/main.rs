//! `glcode`: unified desktop IDE launcher, remote RPC workspace host, MCP server,
//! polyglot CLI tools, and the performance budget benchmark gate.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Duration, Instant};

use glcode_core::agents::{detect_ai_harnesses, McpServer};
use glcode_core::idea_import::import_from_idea_dir;
use glcode_core::project::{detect_installed_sdks, detect_project};
use glcode_core::run_config::save_run_config;
use glcode_core::themes::builtin_themes;
use glcode_db::{discover_datasources_from_workspace, SqliteConnection};
use glcode_docker::{
    compose_run_markers, discover_compose_files, excluded_volume_dirs, parse_compose_file,
};
use glcode_editor::{
    apply_postfix, suggest_postfix, EditorDocument, EditorLanguage, LargeFileViewer,
};
use glcode_index::metadata::render_run_config_toml;
use glcode_index::replace::{apply_replace_preview, FindInFilesQuery};
use glcode_index::scanner::ScanConfig;
use glcode_index::search::{IndexState, SearchScope};
use glcode_index::trigram::FindOptions;
use glcode_index::WorkspaceIndex;
use glcode_k8s::KubeConfig;
use glcode_lsp::client::LspLaunchConfig;
use glcode_lsp::{GoTestRunner, LspClient, TestCaseNode};
use glcode_plugin_host::{load_plugin_from_dir, PluginHost};
use glcode_remote::{
    read_frame, write_frame, RemoteFindMatch, RemoteGitFile, RemoteSearchHit, RpcEnvelope,
    RpcMessage, RpcRequest, RpcResponse, PROTOCOL_VERSION,
};
use glcode_ui::{render_headless_frame, render_scene_ascii, WorkbenchState};
use glcode_vcs::{GitRepo, LogFilter};

fn main() {
    glcode_common::startup::init();
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        #[cfg(feature = "gui")]
        {
            if let Err(err) = glcode_ui::launch_welcome_or_ide(None) {
                eprintln!("error: {err}");
                process::exit(1);
            }
            return;
        }
        #[cfg(not(feature = "gui"))]
        {
            print_usage();
            return;
        }
    }
    if matches!(args[0].as_str(), "-h" | "--help" | "help") {
        print_usage();
        return;
    }

    let result = match args[0].as_str() {
        "gui" => cmd_gui(&args[1..]),
        "host" => cmd_host(&args[1..]),
        "mcp" => cmd_mcp(&args[1..]),
        "index" => cmd_index(&args[1..]),
        "search" => cmd_search(&args[1..]),
        "find" => cmd_find(&args[1..]),
        "replace" => cmd_replace(&args[1..]),
        "endpoints" => cmd_endpoints(&args[1..]),
        "markers" => cmd_markers(&args[1..]),
        "test" => cmd_test(&args[1..]),
        "postfix" => cmd_postfix(&args[1..]),
        "gopls-probe" => cmd_gopls_probe(&args[1..]),
        "git" => cmd_git(&args[1..]),
        "db" => cmd_db(&args[1..]),
        "docker" => cmd_docker(&args[1..]),
        "k8s" => cmd_k8s(),
        "plugins" => cmd_plugins(&args[1..]),
        "agents" => cmd_agents(),
        "themes" => cmd_themes(),
        "import-idea" => cmd_import_idea(&args[1..]),
        "doctor" => cmd_doctor(&args[1..]),
        "headless" => cmd_headless(&args[1..]),
        "bench" => cmd_bench(&args[1..]),
        path if Path::new(path).is_dir() => cmd_gui(&args),
        other => Err(format!(
            "unknown subcommand `{other}` (run `glcode --help`)"
        )),
    };

    if let Err(err) = result {
        eprintln!("error: {err}");
        process::exit(1);
    }
}

fn print_usage() {
    println!(
        "GLCode IDE v{} — Clean-Room Polyglot Desktop IDE\n\n\
         USAGE:\n\
         \tglcode gui [dir]                                Launch native desktop IDE window\n\
         \tglcode headless [dir]                           Render headless UI workbench snapshot\n\
         \tglcode host --stdio [dir]                       Run binary RPC workspace host\n\
         \tglcode mcp <dir>                                Run GLCode MCP server over stdio\n\
         \tglcode index <dir> [--cache <path>]             Build/refresh 3-layer workspace index\n\
         \tglcode search <dir> <query> [--scope ...]       Search Everywhere (CamelHump + Dumb Mode)\n\
         \tglcode find <dir> <pattern> [--regex] [--glob]  Trigram/regex Find in Files\n\
         \tglcode replace <dir> <pat> <rep> [--apply]      Replace in Files with preview\n\
         \tglcode endpoints <dir>                          List unified HTTP endpoints across frameworks\n\
         \tglcode markers <dir> [--emit-toml]              List gutter Run Line Markers\n\
         \tglcode test <dir> [marker_substring]            Run Go tests via `go test -json`\n\
         \tglcode postfix <line_with_dot> [--suggest]      Expand postfix template\n\
         \tglcode gopls-probe <dir> <file> <ln> <col>      Probe live gopls LSP server\n\
         \tglcode git <dir>                                Show branch, status, and commit graph\n\
         \tglcode db <dir> [sql]                           Discover datasources or run SQLite query\n\
         \tglcode docker <dir>                             Inspect compose.yaml services & volume excludes\n\
         \tglcode k8s                                      Inspect kubeconfig contexts & namespaces\n\
         \tglcode plugins [plugin_dir]                     List built-in & local plugins (all tiers)\n\
         \tglcode agents                                   Detect installed AI CLI harnesses\n\
         \tglcode themes                                   List all 8 original TOML themes\n\
         \tglcode import-idea <dir>                        Import .idea run configs & datasources\n\
         \tglcode doctor [dir]                             Inspect SDKs, LSP/DAP tools & workspace\n\
         \tglcode bench [--files N] [--check-budgets]      Run the performance budget benchmark\n",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(feature = "gui")]
fn cmd_gui(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "--startup-probe") {
        // Quit after the first frame and print the startup time (see `glcode bench`).
        env::set_var("GLCODE_STARTUP_PROBE", "1");
    }
    let dir = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .map(PathBuf::from);
    glcode_ui::launch_welcome_or_ide(dir.as_deref())
}

#[cfg(not(feature = "gui"))]
fn cmd_gui(_args: &[String]) -> Result<(), String> {
    Err("GLCode was compiled without the `gui` feature; rebuild with `--features gui` or use `glcode headless`".into())
}

fn cmd_headless(args: &[String]) -> Result<(), String> {
    let dir = args
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let wb = WorkbenchState::open_workspace(&dir)?;
    let frame = render_headless_frame(&wb, 1440, 900);
    print!("{}", render_scene_ascii(&frame));
    Ok(())
}

/// Runs the versioned binary RPC Workspace Host over stdio.
fn cmd_host(args: &[String]) -> Result<(), String> {
    let initial_dir = args.iter().find(|a| !a.starts_with('-')).map(PathBuf::from);
    let mut index: Option<WorkspaceIndex> = match initial_dir {
        Some(ref p) => Some(
            WorkspaceIndex::build(p, &ScanConfig::default())
                .map_err(|e| e.to_string())?
                .0,
        ),
        None => None,
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();

    while let Ok(env) = read_frame(&mut reader) {
        let req_id = env.request_id;
        let response = match env.message {
            RpcMessage::Request(RpcRequest::Ping) => RpcResponse::Pong {
                server_version: env!("CARGO_PKG_VERSION").to_string(),
                protocol_version: PROTOCOL_VERSION,
            },
            RpcMessage::Request(RpcRequest::OpenWorkspace { path }) => {
                match WorkspaceIndex::build(Path::new(&path), &ScanConfig::default()) {
                    Ok((idx, rep)) => {
                        let root = idx.root().display().to_string();
                        index = Some(idx);
                        RpcResponse::WorkspaceOpened {
                            root,
                            file_count: rep.total_files,
                            symbol_count: rep.total_symbols,
                        }
                    }
                    Err(e) => RpcResponse::Error {
                        code: 500,
                        message: e.to_string(),
                    },
                }
            }
            RpcMessage::Request(RpcRequest::ReadFile { rel_path }) => match &index {
                Some(idx) => match confined_path(idx.root(), &rel_path)
                    .and_then(|p| fs::read_to_string(p).map_err(|e| e.to_string()))
                {
                    Ok(content) => RpcResponse::FileContent { rel_path, content },
                    Err(message) => RpcResponse::Error { code: 404, message },
                },
                None => RpcResponse::Error {
                    code: 400,
                    message: "no workspace opened".into(),
                },
            },
            RpcMessage::Request(RpcRequest::WriteFile { rel_path, content }) => match &index {
                Some(idx) => match confined_path(idx.root(), &rel_path).and_then(|p| {
                    glcode_common::atomic_write(p, content.as_bytes()).map_err(|e| e.to_string())
                }) {
                    Ok(()) => RpcResponse::Ok,
                    Err(message) => RpcResponse::Error { code: 500, message },
                },
                None => RpcResponse::Error {
                    code: 400,
                    message: "no workspace opened".into(),
                },
            },
            RpcMessage::Request(RpcRequest::ListFiles) => match &index {
                Some(idx) => {
                    RpcResponse::FileList(idx.files().iter().map(|f| f.rel_path.clone()).collect())
                }
                None => RpcResponse::Error {
                    code: 400,
                    message: "no workspace opened".into(),
                },
            },
            RpcMessage::Request(RpcRequest::SearchEverywhere {
                query,
                scope,
                dumb_mode,
                limit,
            }) => match &index {
                Some(idx) => {
                    let s = match scope {
                        glcode_remote::SearchScope::Files => SearchScope::Files,
                        glcode_remote::SearchScope::Classes => SearchScope::Types,
                        glcode_remote::SearchScope::Symbols => SearchScope::Symbols,
                        glcode_remote::SearchScope::Actions => SearchScope::Actions,
                        glcode_remote::SearchScope::All => SearchScope::All,
                    };
                    let st = if dumb_mode {
                        IndexState::Dumb
                    } else {
                        IndexState::Smart
                    };
                    let resp = idx.search_everywhere(&query, s, st, limit);
                    RpcResponse::SearchResults(
                        resp.hits
                            .into_iter()
                            .map(|h| RemoteSearchHit {
                                name: h.title,
                                rel_path: h.file_path.unwrap_or_default(),
                                line: h.line,
                                score: h.score,
                                kind: h.provider,
                            })
                            .collect(),
                    )
                }
                None => RpcResponse::Error {
                    code: 400,
                    message: "no workspace opened".into(),
                },
            },
            RpcMessage::Request(RpcRequest::FindInFiles {
                pattern,
                regex,
                case_sensitive,
            }) => match &index {
                Some(idx) => {
                    let q = FindInFilesQuery {
                        pattern,
                        is_regex: regex,
                        case_sensitive,
                        ..Default::default()
                    };
                    match idx.find_advanced(&q) {
                        Ok(rep) => RpcResponse::FindResults(
                            rep.matches
                                .into_iter()
                                .map(|m| RemoteFindMatch {
                                    rel_path: m.rel_path,
                                    line: m.line,
                                    column: m.column,
                                    line_text: m.line_text,
                                })
                                .collect(),
                        ),
                        Err(e) => RpcResponse::Error {
                            code: 400,
                            message: e,
                        },
                    }
                }
                None => RpcResponse::Error {
                    code: 400,
                    message: "no workspace opened".into(),
                },
            },
            RpcMessage::Request(RpcRequest::GitStatus) => match &index {
                Some(idx) => match GitRepo::open(idx.root()).and_then(|r| r.status()) {
                    Ok(files) => RpcResponse::GitFiles(
                        files
                            .into_iter()
                            .map(|f| RemoteGitFile {
                                rel_path: f.path,
                                status: format!("{:?}/{:?}", f.index_status, f.worktree_status),
                                staged: f.is_staged,
                            })
                            .collect(),
                    ),
                    Err(e) => RpcResponse::Error {
                        code: 500,
                        message: e.to_string(),
                    },
                },
                None => RpcResponse::Error {
                    code: 400,
                    message: "no workspace opened".into(),
                },
            },
            RpcMessage::Request(RpcRequest::Shutdown) => {
                let _ = write_frame(&mut writer, &RpcEnvelope::response(req_id, RpcResponse::Ok));
                break;
            }
            _ => RpcResponse::Error {
                code: 405,
                message: "unsupported request".into(),
            },
        };
        write_frame(&mut writer, &RpcEnvelope::response(req_id, response))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Resolves a client-supplied workspace-relative path, refusing absolute paths, `..`
/// components and symlinks that lead outside `root`. Works for files that do not exist yet
/// (their parent directory must be inside the workspace).
fn confined_path(root: &Path, rel: &str) -> Result<std::path::PathBuf, String> {
    use std::path::Component;
    let rel_path = Path::new(rel);
    if rel.is_empty()
        || rel_path
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(format!("path `{rel}` is outside the workspace"));
    }
    let root = fs::canonicalize(root).map_err(|e| e.to_string())?;
    let joined = root.join(rel_path);
    let (dir, name) = match fs::canonicalize(&joined) {
        Ok(full) => (
            full.parent().map(Path::to_path_buf),
            full.file_name().map(|n| n.to_owned()),
        ),
        Err(_) => (
            joined.parent().and_then(|p| fs::canonicalize(p).ok()),
            joined.file_name().map(|n| n.to_owned()),
        ),
    };
    match (dir, name) {
        (Some(dir), Some(name)) if dir.starts_with(&root) => Ok(dir.join(name)),
        _ => Err(format!("path `{rel}` is outside the workspace")),
    }
}

fn cmd_mcp(args: &[String]) -> Result<(), String> {
    let dir = args.first().ok_or("usage: glcode mcp <dir>")?;
    let (index, _) =
        WorkspaceIndex::build(Path::new(dir), &ScanConfig::default()).map_err(|e| e.to_string())?;
    // Exclusions: the built-in defaults plus the user's settings. A project's own
    // `.glcode/settings.toml` may add patterns but never remove protection.
    let user_settings = glcode_common::paths::config_file("settings.toml");
    let mut excluded = glcode_core::settings::AiSettings::default().excluded_file_globs;
    for layer in [
        glcode_core::settings::Settings::load_layered(user_settings.as_deref(), None),
        glcode_core::settings::Settings::load_layered(None, Some(Path::new(dir))),
    ] {
        for pat in layer.ai.excluded_file_globs {
            if !excluded.contains(&pat) {
                excluded.push(pat);
            }
        }
    }
    let server = McpServer::new(&index, excluded);
    let stdin = io::stdin();
    let stdout = io::stdout();
    server
        .serve_stdio(stdin.lock(), stdout.lock())
        .map_err(|e| e.to_string())
}

fn cmd_index(args: &[String]) -> Result<(), String> {
    let dir = args
        .first()
        .ok_or("usage: glcode index <dir> [--cache <path>]")?;
    let mut cache: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--cache" && i + 1 < args.len() {
            cache = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else {
            i += 1;
        }
    }

    let cfg = ScanConfig::default();
    let (index, report) = if let Some(ref cpath) = cache {
        WorkspaceIndex::open_or_build(Path::new(dir), cpath, &cfg).map_err(|e| e.to_string())?
    } else {
        WorkspaceIndex::build(Path::new(dir), &cfg).map_err(|e| e.to_string())?
    };

    if let Some(ref cpath) = cache {
        index.save_cache(cpath).map_err(|e| e.to_string())?;
    }

    println!(
        "Indexed {} in {:.2} ms",
        index.root().display(),
        ms(report.elapsed)
    );
    println!(
        "  files: {} total ({} indexed, {} reused from cache, {} removed)",
        report.total_files,
        report.indexed_files,
        report.reused_unchanged_files,
        report.removed_files
    );
    println!(
        "  indexes: {} symbols, {} unique trigrams, {} gutter run markers, {} endpoints, {} framework inspections",
        report.total_symbols,
        report.total_trigrams,
        report.total_run_markers,
        index.metadata().endpoints.len(),
        index.metadata().framework_inspections.len()
    );
    if !report.warnings.is_empty() {
        println!("  warnings ({}):", report.warnings.len());
        for w in &report.warnings {
            println!("    - {w:?}");
        }
    }
    Ok(())
}

fn cmd_search(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("usage: glcode search <dir> <query> [--scope ...] [--dumb] [--limit N]".into());
    }
    let dir = Path::new(&args[0]);
    let query = &args[1];
    let mut scope = SearchScope::All;
    let mut state = IndexState::Smart;
    let mut limit = 15usize;

    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--scope" if i + 1 < args.len() => {
                scope = SearchScope::parse(&args[i + 1])
                    .ok_or_else(|| format!("unknown scope `{}`", args[i + 1]))?;
                i += 2;
            }
            "--dumb" => {
                state = IndexState::Dumb;
                i += 1;
            }
            "--limit" if i + 1 < args.len() => {
                limit = args[i + 1].parse().map_err(|_| "invalid --limit")?;
                i += 2;
            }
            _ => i += 1,
        }
    }

    let (index, _) =
        WorkspaceIndex::build(dir, &ScanConfig::default()).map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let resp = index.search_everywhere(query, scope, state, limit);
    let elapsed = t0.elapsed();

    println!(
        "Search Everywhere query={:?} scope={:?} state={:?} ({} hits in {:.3} ms)",
        resp.query,
        resp.scope,
        resp.index_state,
        resp.hits.len(),
        ms(elapsed)
    );
    if !resp.skipped_smart_providers.is_empty() {
        println!(
            "  [Dumb Mode] skipped: {}",
            resp.skipped_smart_providers.join(", ")
        );
    }
    for (idx, hit) in resp.hits.iter().enumerate() {
        println!(
            "  {:2}. [{:<11}] {:<36} score={:<4} | {} ({})",
            idx + 1,
            hit.provider,
            hit.title,
            hit.score,
            hit.subtitle,
            hit.detail
        );
    }
    Ok(())
}

fn cmd_find(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err("usage: glcode find <dir> <pattern> [--regex] [--glob <mask>] [--case-sensitive] [--whole-word]".into());
    }
    let dir = Path::new(&args[0]);
    let mut q = FindInFilesQuery {
        pattern: args[1].clone(),
        ..Default::default()
    };
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--regex" => {
                q.is_regex = true;
                i += 1;
            }
            "--case-sensitive" => {
                q.case_sensitive = true;
                i += 1;
            }
            "--whole-word" => {
                q.whole_word = true;
                i += 1;
            }
            "--glob" if i + 1 < args.len() => {
                q.include_glob = Some(args[i + 1].clone());
                i += 2;
            }
            _ => i += 1,
        }
    }

    let (index, _) =
        WorkspaceIndex::build(dir, &ScanConfig::default()).map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let rep = index.find_advanced(&q)?;
    let elapsed = t0.elapsed();

    println!(
        "Find in Files {:?}: {} matches in {:.3} ms (trigrams={}, candidates={}/{}, pruned={:.1}%)",
        q.pattern,
        rep.matches.len(),
        ms(elapsed),
        rep.used_trigrams,
        rep.candidate_files,
        rep.total_files,
        rep.pruned_percent()
    );
    for m in &rep.matches {
        println!(
            "  {}:{}:{}: {}",
            m.rel_path,
            m.line,
            m.column,
            m.line_text.trim()
        );
    }
    Ok(())
}

fn cmd_replace(args: &[String]) -> Result<(), String> {
    if args.len() < 3 {
        return Err("usage: glcode replace <dir> <pattern> <replacement> [--regex] [--glob <mask>] [--apply]".into());
    }
    let dir = Path::new(&args[0]);
    let mut q = FindInFilesQuery {
        pattern: args[1].clone(),
        ..Default::default()
    };
    let replacement = &args[2];
    let mut apply = false;
    let mut i = 3;
    while i < args.len() {
        match args[i].as_str() {
            "--regex" => {
                q.is_regex = true;
                i += 1;
            }
            "--glob" if i + 1 < args.len() => {
                q.include_glob = Some(args[i + 1].clone());
                i += 2;
            }
            "--apply" => {
                apply = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let (index, _) =
        WorkspaceIndex::build(dir, &ScanConfig::default()).map_err(|e| e.to_string())?;
    let preview = index.preview_replace(&q, replacement)?;
    println!(
        "Replace Preview: {} replacements across {} files",
        preview.total_replacements, preview.files_affected
    );
    for item in preview.items.iter().take(30) {
        println!(
            "  {}:{}\n    - {}\n    + {}",
            item.rel_path,
            item.line,
            item.before.trim(),
            item.after.trim()
        );
    }
    if apply {
        let written = apply_replace_preview(index.root(), &preview).map_err(|e| e.to_string())?;
        println!("Applied replacements to {written} file(s).");
    } else {
        println!("(Dry run — pass --apply to write changes atomically.)");
    }
    Ok(())
}

fn cmd_endpoints(args: &[String]) -> Result<(), String> {
    let dir = args.first().ok_or("usage: glcode endpoints <dir>")?;
    let (index, _) =
        WorkspaceIndex::build(Path::new(dir), &ScanConfig::default()).map_err(|e| e.to_string())?;
    println!(
        "Unified Endpoints Panel ({}):",
        index.metadata().endpoints.len()
    );
    for ep in &index.metadata().endpoints {
        println!(
            "  {:<6} {:<30} [{:<14}] -> {} ({}:{})",
            ep.method, ep.path, ep.framework, ep.handler, ep.rel_path, ep.line
        );
    }
    if !index.metadata().framework_inspections.is_empty() {
        println!(
            "\nFramework Inspections ({}):",
            index.metadata().framework_inspections.len()
        );
        for ins in &index.metadata().framework_inspections {
            println!(
                "  [{}] {}:{} ({}) {}",
                ins.code, ins.rel_path, ins.line, ins.framework, ins.message
            );
        }
    }
    Ok(())
}

fn cmd_markers(args: &[String]) -> Result<(), String> {
    let dir = args
        .first()
        .ok_or("usage: glcode markers <dir> [--emit-toml]")?;
    let emit_toml = args.iter().any(|a| a == "--emit-toml");
    let (index, _) =
        WorkspaceIndex::build(Path::new(dir), &ScanConfig::default()).map_err(|e| e.to_string())?;

    println!("Gutter Run Line Markers ({}):", index.run_markers().len());
    for m in index.run_markers() {
        println!(
            "  [{:<10}] {}:{}  {}  (id={})",
            m.kind.label(),
            m.rel_path,
            m.line,
            m.display_name,
            m.id
        );
        println!("               cmd: {}", m.command.join(" "));
        if emit_toml {
            println!(
                "--- .glcode/run/{}.toml ---",
                m.id.replace([':', '/', '.'], "_")
            );
            print!("{}", render_run_config_toml(m));
        }
    }
    Ok(())
}

fn cmd_test(args: &[String]) -> Result<(), String> {
    let dir = Path::new(
        args.first()
            .ok_or("usage: glcode test <dir> [marker_id_substring]")?,
    );
    let filter_sub = args.get(1).map(|s| s.as_str());
    let (index, _) =
        WorkspaceIndex::build(dir, &ScanConfig::default()).map_err(|e| e.to_string())?;
    let runner = GoTestRunner::new();

    let output = if let Some(sub) = filter_sub {
        let marker = index
            .run_markers()
            .iter()
            .find(|m| m.id.contains(sub) || m.display_name.contains(sub))
            .ok_or_else(|| format!("no gutter run marker matching `{sub}`"))?;
        println!(
            "Running marker: {} ({}:{})",
            marker.display_name, marker.rel_path, marker.line
        );
        runner.run_marker(dir, marker).map_err(|e| e.to_string())?
    } else {
        runner
            .run_package(dir, "./...", None)
            .map_err(|e| e.to_string())?
    };

    println!("Command: {}", output.command.join(" "));
    println!(
        "Result: exit={} | passed={} failed={} skipped={} (events={})",
        output.exit_code,
        output.tree.passed,
        output.tree.failed,
        output.tree.skipped,
        output.tree.raw_events
    );
    for pkg in output.tree.packages.values() {
        println!("  [{}] {}", pkg.status.symbol(), pkg.package);
        for t in pkg.tests.values() {
            print_test_node(t, 2);
        }
    }
    if let Some(rerun) = output.tree.rerun_failed_filter() {
        println!("Rerun failed filter: -run {rerun}");
    }
    if !output.stderr.trim().is_empty() {
        eprintln!("stderr:\n{}", output.stderr);
    }
    Ok(())
}

fn print_test_node(node: &TestCaseNode, depth: usize) {
    let pad = "  ".repeat(depth);
    let dur = node
        .elapsed_secs
        .map(|s| format!(" ({s:.3}s)"))
        .unwrap_or_default();
    println!("{pad}[{}] {}{}", node.status.symbol(), node.name, dur);
    for child in node.children.values() {
        print_test_node(child, depth + 1);
    }
}

fn cmd_postfix(args: &[String]) -> Result<(), String> {
    let line = args
        .first()
        .ok_or("usage: glcode postfix <line> [--suggest]")?;
    let suggest_only = args.iter().any(|a| a == "--suggest");
    if suggest_only {
        let cands = suggest_postfix(line, line.len());
        println!("Postfix candidates for {:?} ({}):", line, cands.len());
        for c in cands {
            println!(
                "  .{:<8} — {} | expr={:?}",
                c.key, c.description, c.expression
            );
        }
        return Ok(());
    }
    match apply_postfix(line) {
        Some((expanded, caret, edit)) => {
            println!(
                "Expanded .{} on expr={:?} (caret byte {}):",
                edit.template_key, edit.expression, caret
            );
            println!("{expanded}");
            Ok(())
        }
        None => Err(format!("no postfix template matched end of `{line}`")),
    }
}

fn cmd_gopls_probe(args: &[String]) -> Result<(), String> {
    if args.len() < 4 {
        return Err(
            "usage: glcode gopls-probe <dir> <rel_file> <line_1based> <col_1based> [symbol_query]"
                .into(),
        );
    }
    let dir = Path::new(&args[0]);
    let rel_file = Path::new(&args[1]);
    let line: u32 = args[2].parse().map_err(|_| "invalid line")?;
    let col: u32 = args[3].parse().map_err(|_| "invalid col")?;
    let sym_query = args.get(4).map(|s| s.as_str()).unwrap_or("Token");

    let t0 = Instant::now();
    let mut client =
        LspClient::start_gopls(dir, &LspLaunchConfig::default()).map_err(|e| e.to_string())?;
    println!(
        "Connected to LSP server: {} {} (handshake {:.1} ms)",
        client.server_name.as_deref().unwrap_or("gopls"),
        client.server_version.as_deref().unwrap_or(""),
        ms(t0.elapsed())
    );
    client.did_open(rel_file).map_err(|e| e.to_string())?;

    let t_def = Instant::now();
    let defs = client
        .goto_definition(rel_file, line, col)
        .map_err(|e| e.to_string())?;
    println!("textDocument/definition ({:.1} ms):", ms(t_def.elapsed()));
    for d in &defs {
        let p = d
            .path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| d.uri.clone());
        println!("  -> {}:{}:{}", p, d.start_line, d.start_col);
    }

    let t_hov = Instant::now();
    let hover = client
        .hover(rel_file, line, col)
        .map_err(|e| e.to_string())?;
    println!("textDocument/hover ({:.1} ms):", ms(t_hov.elapsed()));
    if let Some(h) = hover {
        for l in h.lines().take(6) {
            println!("  | {l}");
        }
    }

    let t_sym = Instant::now();
    let syms = client
        .workspace_symbol(sym_query)
        .map_err(|e| e.to_string())?;
    println!(
        "workspace/symbol {:?} -> {} results ({:.1} ms):",
        sym_query,
        syms.len(),
        ms(t_sym.elapsed())
    );
    for s in syms.iter().take(10) {
        let p = s
            .location
            .path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| s.location.uri.clone());
        println!("  * {} ({}:{})", s.name, p, s.location.start_line);
    }

    client.shutdown().map_err(|e| e.to_string())?;
    Ok(())
}

fn cmd_git(args: &[String]) -> Result<(), String> {
    let dir = args
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let repo = GitRepo::open(&dir).map_err(|e| e.to_string())?;
    let branch = repo
        .current_branch()
        .unwrap_or_else(|_| "(detached)".into());
    let status = repo.status().map_err(|e| e.to_string())?;
    let log = repo
        .commit_log_graph(&LogFilter {
            limit: Some(10),
            ..Default::default()
        })
        .unwrap_or_default();
    println!("Git branch: {branch} | changed files: {}", status.len());
    for s in &status {
        println!(
            "  [{:?}/{:?}] {}",
            s.index_status, s.worktree_status, s.path
        );
    }
    for c in &log {
        println!("  * {} {} ({})", c.short_hash, c.subject, c.author);
    }
    Ok(())
}

fn cmd_db(args: &[String]) -> Result<(), String> {
    let dir = args
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let discovered = discover_datasources_from_workspace(&dir);
    println!("Auto-discovered datasources ({}):", discovered.len());
    for ds in &discovered {
        println!(
            "  - {} [{:?}] host={:?} db={:?}",
            ds.name, ds.engine, ds.host, ds.database
        );
    }
    if let Some(sql) = args.get(1) {
        let conn = SqliteConnection::open_in_memory().map_err(|e| e.to_string())?;
        let res = conn.execute_query(sql).map_err(|e| e.to_string())?;
        println!(
            "SQLite query ({} rows, {} ms):",
            res.rows.len(),
            res.elapsed_ms
        );
        println!("  {}", res.columns.join(" | "));
        for r in &res.rows {
            let line: Vec<String> = r.iter().map(|c| c.to_display_string()).collect();
            println!("  {}", line.join(" | "));
        }
    }
    Ok(())
}

fn cmd_docker(args: &[String]) -> Result<(), String> {
    let dir = args
        .first()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let files = discover_compose_files(&dir);
    if files.is_empty() {
        println!(
            "No compose.yaml / docker-compose.yml found in {}",
            dir.display()
        );
        return Ok(());
    }
    for f in files {
        let proj = parse_compose_file(&f).map_err(|e| e.to_string())?;
        println!(
            "Compose file: {} ({} services)",
            f.display(),
            proj.services.len()
        );
        for m in compose_run_markers(&proj, &f.display().to_string()) {
            println!(
                "  [line {:>3}] {} -> {}",
                m.line,
                m.display_name,
                m.command.join(" ")
            );
        }
        let excluded = excluded_volume_dirs(&proj);
        if !excluded.is_empty() {
            println!("  Auto-excluded indexer volumes: {}", excluded.join(", "));
        }
    }
    Ok(())
}

fn cmd_k8s() -> Result<(), String> {
    let cfg = KubeConfig::discover_default().map_err(|e| e.to_string())?;
    println!(
        "Kubeconfig: current-context={:?}, namespace={}, contexts={}",
        cfg.current_context,
        cfg.current_namespace(),
        cfg.contexts.len()
    );
    for c in &cfg.contexts {
        println!(
            "  - {} (cluster={}, ns={:?})",
            c.name, c.cluster, c.namespace
        );
    }
    Ok(())
}

fn cmd_plugins(args: &[String]) -> Result<(), String> {
    let mut host = PluginHost::with_builtins().map_err(|e| e.to_string())?;
    if let Some(dir) = args.first() {
        load_plugin_from_dir(&mut host, Path::new(dir)).map_err(|e| e.to_string())?;
    }
    println!("Loaded GLCode Plugins ({}):", host.list_plugins().len());
    for p in host.list_plugins() {
        println!(
            "  - {:<24} v{:<8} [{:?}] state={:?} ({})",
            p.manifest.id, p.manifest.version, p.manifest.tier, p.state, p.manifest.name
        );
    }
    Ok(())
}

fn cmd_agents() -> Result<(), String> {
    println!("AI CLI Harnesses:");
    for h in detect_ai_harnesses() {
        println!(
            "  - {:<18} bin={:<8} path={} version={}",
            h.kind.display_name(),
            h.binary,
            h.installed_path.as_deref().unwrap_or("not installed"),
            h.version.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

fn cmd_themes() -> Result<(), String> {
    println!("GLCode Clean-Room Themes ({}):", builtin_themes().len());
    for t in builtin_themes() {
        println!(
            "  - {:<20} {:<20} [{:?}] editor_bg={} accent={}",
            t.id, t.name, t.appearance, t.ui.editor_bg, t.ui.accent
        );
    }
    Ok(())
}

fn cmd_import_idea(args: &[String]) -> Result<(), String> {
    let dir = Path::new(args.first().ok_or("usage: glcode import-idea <dir>")?);
    let rep = import_from_idea_dir(dir);
    for rc in &rep.run_configs {
        save_run_config(dir, rc).map_err(|e| e.to_string())?;
    }
    println!(
        "Imported from .idea: {} run configuration(s) -> .glcode/run/*.toml, {} datasource(s)",
        rep.run_configs.len(),
        rep.data_sources.len()
    );
    Ok(())
}

fn cmd_doctor(args: &[String]) -> Result<(), String> {
    println!("=== GLCode System & Toolchain Doctor ===");
    for sdk in detect_installed_sdks() {
        println!(
            "  {:<15} {:<10} {}",
            sdk.name,
            if sdk.path.is_some() {
                "[OK]"
            } else {
                "[missing]"
            },
            sdk.version.as_deref().unwrap_or("-")
        );
    }
    #[cfg(feature = "gui")]
    {
        println!("\n=== Desktop GUI ===");
        if glcode_ui::svg_icons_supported() {
            println!("  {:<15} [OK]", "SVG icons");
        } else {
            println!(
                "  {:<15} [missing]  install librsvg (macOS: brew install librsvg adwaita-icon-theme)",
                "SVG icons"
            );
        }
    }
    println!("\n=== AI CLI Harnesses ===");
    for h in detect_ai_harnesses() {
        println!(
            "  {:<18} {}",
            h.kind.display_name(),
            h.installed_path.as_deref().unwrap_or("[missing]")
        );
    }
    if let Some(dir) = args.first() {
        let det = detect_project(Path::new(dir));
        println!("\n=== Project `{}` ===", det.name);
        println!("  Detected stacks: {:?}", det.kinds);
        println!("  Discovered scripts: {}", det.scripts.len());
    }
    Ok(())
}

/// Benchmarks all performance-budget metrics and optionally fails CI on budget violation (`--check-budgets`).
fn cmd_bench(args: &[String]) -> Result<(), String> {
    let mut num_files = 300usize;
    let mut check_budgets = false;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--files" && i + 1 < args.len() {
            num_files = args[i + 1].parse().map_err(|_| "invalid --files")?;
            i += 2;
        } else if args[i] == "--check-budgets" {
            check_budgets = true;
            i += 1;
        } else {
            i += 1;
        }
    }

    let tmp_dir = env::temp_dir().join(format!("glcode-bench-{}", process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    // Keep the benchmark out of the user's profile (recent projects, trust, icon cache).
    let profile_dir = env::temp_dir().join(format!("glcode-bench-profile-{}", process::id()));
    let _ = fs::remove_dir_all(&profile_dir);
    let (bench_data, bench_config) = (profile_dir.join("data"), profile_dir.join("config"));
    fs::create_dir_all(&bench_data).map_err(|e| e.to_string())?;
    fs::create_dir_all(&bench_config).map_err(|e| e.to_string())?;
    env::set_var("GLCODE_DATA_DIR", &bench_data);
    env::set_var("GLCODE_CONFIG_DIR", &bench_config);
    fs::write(
        tmp_dir.join("go.mod"),
        "module example.com/bench\n\ngo 1.24\n",
    )
    .map_err(|e| e.to_string())?;

    let mut total_lines = 2usize;
    for idx in 0..num_files {
        let pkg = format!("pkg{:03}", idx / 10);
        let pkg_dir = tmp_dir.join("internal").join(&pkg);
        fs::create_dir_all(&pkg_dir).map_err(|e| e.to_string())?;
        let mut src = format!(
            "package {pkg}\n\ntype Service{idx} struct {{\n\tID int\n\tName string\n}}\n\ntype Handler{idx} interface {{\n\tProcess{idx}(payload string) error\n}}\n\n"
        );
        for m in 0..10 {
            src.push_str(&format!(
                "func (s *Service{idx}) ProcessMethod{m}(input string) string {{\n\tvar acc = input\n\tfor i := 0; i < 3; i++ {{\n\t\tacc = acc + s.Name\n\t}}\n\treturn acc\n}}\n\n"
            ));
        }
        if idx == num_files.saturating_sub(1).min(217) {
            src.push_str("const GlcodeGoldenNeedle = \"hyper_rare_sentinel_token_999\"\n");
        }
        total_lines += src.lines().count();
        fs::write(pkg_dir.join(format!("service_{idx:03}.go")), src).map_err(|e| e.to_string())?;
    }

    let cfg = ScanConfig::default();
    let (index, full_report) = WorkspaceIndex::build(&tmp_dir, &cfg).map_err(|e| e.to_string())?;
    let cache_path = tmp_dir.join(".glcode/index.bin");
    let t_save = Instant::now();
    index.save_cache(&cache_path).map_err(|e| e.to_string())?;
    let save_ms = ms(t_save.elapsed());
    let cache_bytes = fs::metadata(&cache_path).map(|m| m.len()).unwrap_or(0);

    let t_load = Instant::now();
    let (mut loaded, inc_report) =
        WorkspaceIndex::open_or_build(&tmp_dir, &cache_path, &cfg).map_err(|e| e.to_string())?;
    let warm_reload_ms = ms(t_load.elapsed());

    // Incremental 1-file refresh
    let touched = tmp_dir.join("internal/pkg000/service_000.go");
    let mut existing = fs::read_to_string(&touched).map_err(|e| e.to_string())?;
    existing.push_str("\nfunc AddedIncrementally() {}\n");
    fs::write(&touched, existing).map_err(|e| e.to_string())?;
    let one_file_report = loaded.refresh(&cfg).map_err(|e| e.to_string())?;

    // Search Everywhere p95
    let queries = [
        "Service217",
        "PM5",
        "Handler100",
        "srv_00",
        "AddedInc",
        "SearchEv",
        "Service0",
        "ProcessMethod9",
    ];
    let mut se_times_us = Vec::with_capacity(40);
    for r in 0..40 {
        let q = queries[r % queries.len()];
        let t = Instant::now();
        let _ = index.search_everywhere(q, SearchScope::All, IndexState::Smart, 20);
        se_times_us.push(t.elapsed().as_micros());
    }
    se_times_us.sort_unstable();
    let se_p95_ms = se_times_us[(se_times_us.len() * 95) / 100] as f64 / 1000.0;

    // Find in Files: a term that occurs in many files (the realistic case; a rare token is
    // answered by trigram pruning alone and measures almost nothing).
    let t_find = Instant::now();
    let find_rep = index.find_in_files("ProcessMethod", &FindOptions::default());
    let find_ms = ms(t_find.elapsed());
    if find_rep.matches.is_empty() {
        return Err("bench: Find in Files returned no matches for a common term".into());
    }

    // Open 10,000-line file with syntax highlighting (target < 50 ms, limit < 150 ms)
    let mut ten_k = String::with_capacity(450_000);
    for ln in 0..10_000 {
        ten_k.push_str(&format!(
            "func BenchLine{ln}(x int) int {{ return x + {ln} }}\n"
        ));
    }
    let t_open10k = Instant::now();
    let mut doc10k = EditorDocument::from_text(&ten_k, EditorLanguage::Go);
    let open_10k_ms = ms(t_open10k.elapsed());

    // Keystroke latency p99 across 100 edits (target < 16 ms, limit < 33 ms).
    // Measures the model work done per keystroke in the GUI: the edit (incremental
    // highlighting, fold shifting) plus breadcrumbs, typed in the middle of the file with
    // timestamps far enough apart that undo coalescing does not hide the cost.
    // The structure panel computes the outline when a file is opened.
    let _ = doc10k.outline();
    let mid = doc10k.buffer.line_to_byte(5_000);
    doc10k.cursors = glcode_editor::CursorSet::new(mid);
    let mut key_us = Vec::with_capacity(100);
    for k in 0..100u64 {
        let tk = Instant::now();
        let _ = doc10k.insert_text("a", k * 5_000);
        let _ = doc10k.breadcrumbs();
        key_us.push(tk.elapsed().as_micros());
    }
    key_us.sort_unstable();
    let key_p99_ms = key_us[(key_us.len() * 99) / 100] as f64 / 1000.0;

    // Open a 100 MiB log (real text, not a sparse file) as a bounded read-only preview.
    let big_path = tmp_dir.join("huge_100mb.log");
    {
        use std::io::Write as _;
        let mut f = io::BufWriter::new(fs::File::create(&big_path).map_err(|e| e.to_string())?);
        let line = "2026-01-01T00:00:00Z INFO request handled path=/api/v1/items status=200\n";
        let mut written = 0usize;
        while written < 100 * 1024 * 1024 {
            f.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
            written += line.len();
        }
        f.flush().map_err(|e| e.to_string())?;
    }
    let t_big = Instant::now();
    let big_doc = EditorDocument::open_file(&big_path).map_err(|e| e.to_string())?;
    let viewer = LargeFileViewer::open(&big_path).map_err(|e| e.to_string())?;
    let _win = viewer
        .read_byte_window(0, 4096)
        .map_err(|e| e.to_string())?;
    let open_100mb_ms = ms(t_big.elapsed());
    assert!(big_doc.is_large_file());

    // Cold headless workbench startup (target < 1000 ms, limit < 2000 ms): without the
    // index cache saved above, otherwise this measures a warm start.
    let _ = fs::remove_file(&cache_path);
    let _ = fs::remove_file(&big_path);
    let t_cold = Instant::now();
    let wb = WorkbenchState::open_workspace(&tmp_dir)?;
    let _frame = render_headless_frame(&wb, 1440, 900);
    let cold_start_ms = ms(t_cold.elapsed());
    drop(wb);

    // Warm open, the everyday case: the index cache written by the cold open is reused.
    let cache_wait = Instant::now();
    while !cache_path.exists() && cache_wait.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let t_warm = Instant::now();
    let wb = WorkbenchState::open_workspace(&tmp_dir)?;
    let _frame = render_headless_frame(&wb, 1440, 900);
    let warm_start_ms = ms(t_warm.elapsed());
    drop(wb);

    // Instant open (the GUI path): the index cache only, verification deferred.
    let t_instant = Instant::now();
    let wb = WorkbenchState::open_workspace_deferred_with_progress(&tmp_dir, |_| {})?;
    let _frame = render_headless_frame(&wb, 1440, 900);
    let instant_open_ms = ms(t_instant.elapsed());
    drop(wb);

    // The real desktop path, process start to first painted frame (needs a display).
    let gui_first_frame_ms = gui_startup_probe(&tmp_dir)?;

    let _ = fs::remove_dir_all(&tmp_dir);
    let _ = fs::remove_dir_all(&profile_dir);

    println!(
        "=== GLCode Performance Budget Benchmark ({num_files} Go files, {total_lines} LOC) ==="
    );
    println!(
        "  Cold workbench startup      : {:>8.2} ms  (target < 1000 ms, limit < 2000 ms)",
        cold_start_ms
    );
    println!(
        "  Warm workbench startup      : {:>8.2} ms  (target <  150 ms, limit <  400 ms)",
        warm_start_ms
    );
    println!(
        "  Instant open (GUI path)     : {:>8.2} ms  (target <   50 ms, limit <  200 ms)",
        instant_open_ms
    );
    match gui_first_frame_ms {
        Some(v) => println!(
            "  GUI start → first frame     : {v:>8.2} ms  (target <  600 ms, limit < 1000 ms)"
        ),
        None => println!(
            "  GUI start → first frame     :  skipped  (no display or GLCODE_BENCH_NO_GUI)"
        ),
    }
    println!(
        "  Open 10,000-line file + hl  : {:>8.2} ms  (target <   50 ms, limit <  150 ms)",
        open_10k_ms
    );
    println!(
        "  Keystroke edit latency p99  : {:>8.2} ms  (target <   16 ms, limit <   33 ms)",
        key_p99_ms
    );
    println!("  Initial 3-layer index build : {:>8.2} ms  (target <60000 ms) [files={}, syms={}, trigrams={}]", ms(full_report.elapsed), full_report.total_files, full_report.total_symbols, full_report.total_trigrams);
    println!(
        "  Binary cache save (.bin)    : {:>8.2} ms  (size = {:.1} KiB)",
        save_ms,
        cache_bytes as f64 / 1024.0
    );
    println!(
        "  Warm cache load + verify    : {:>8.2} ms  (reused={}/{})",
        warm_reload_ms, inc_report.reused_unchanged_files, inc_report.total_files
    );
    println!(
        "  Incremental 1-file refresh  : {:>8.2} ms  (indexed={}, reused={})",
        ms(one_file_report.elapsed),
        one_file_report.indexed_files,
        one_file_report.reused_unchanged_files
    );
    println!(
        "  Search Everywhere (p95)     : {:>8.2} ms  (target <   50 ms, limit <  150 ms)",
        se_p95_ms
    );
    println!("  Find in Files (trigram)     : {:>8.2} ms  (target <  100 ms, limit < 1000 ms) [pruned={:.1}%]", find_ms, find_rep.pruned_percent());
    println!(
        "  Open 100 MiB file (O(1) RAM): {:>8.2} ms  (read-only lazy viewer)",
        open_100mb_ms
    );

    let report_json = serde_json::json!({
        "cold_start_ms": cold_start_ms,
        "warm_start_ms": warm_start_ms,
        "instant_open_ms": instant_open_ms,
        "gui_first_frame_ms": gui_first_frame_ms,
        "open_10k_lines_ms": open_10k_ms,
        "keystroke_p99_ms": key_p99_ms,
        "initial_index_ms": ms(full_report.elapsed),
        "search_everywhere_p95_ms": se_p95_ms,
        "find_in_files_ms": find_ms,
        "open_100mb_ms": open_100mb_ms,
    });

    if check_budgets {
        let _ = fs::write(
            "bench-report.json",
            serde_json::to_string_pretty(&report_json).unwrap(),
        );
        let mut failures = Vec::new();
        if cold_start_ms >= 2000.0 {
            failures.push(format!("cold_start_ms {cold_start_ms:.2} >= 2000"));
        }
        if warm_start_ms >= 400.0 {
            failures.push(format!("warm_start_ms {warm_start_ms:.2} >= 400"));
        }
        if instant_open_ms >= 200.0 {
            failures.push(format!("instant_open_ms {instant_open_ms:.2} >= 200"));
        }
        if let Some(v) = gui_first_frame_ms {
            if v >= 1000.0 {
                failures.push(format!("gui_first_frame_ms {v:.2} >= 1000"));
            }
        }
        if open_10k_ms >= 150.0 {
            failures.push(format!("open_10k_lines_ms {open_10k_ms:.2} >= 150"));
        }
        if key_p99_ms >= 33.0 {
            failures.push(format!("keystroke_p99_ms {key_p99_ms:.2} >= 33"));
        }
        if se_p95_ms >= 150.0 {
            failures.push(format!("search_everywhere_p95_ms {se_p95_ms:.2} >= 150"));
        }
        if find_ms >= 1000.0 {
            failures.push(format!("find_in_files_ms {find_ms:.2} >= 1000"));
        }
        if open_100mb_ms >= 250.0 {
            failures.push(format!("open_100mb_ms {open_100mb_ms:.2} >= 250"));
        }
        if !failures.is_empty() {
            return Err(format!(
                "performance budget violation: {}",
                failures.join("; ")
            ));
        }
        println!("  [PASS] All performance budgets satisfied.");
    }

    let _ = BTreeMap::<String, String>::new();
    Ok(())
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Runs `glcode gui --startup-probe <dir>` three times and returns the fastest of the last two
/// runs (the first one also builds the icon cache). `None` without a display, without the GUI
/// feature, or with `GLCODE_BENCH_NO_GUI` set.
fn gui_startup_probe(dir: &Path) -> Result<Option<f64>, String> {
    let has_display = env::var_os("DISPLAY").is_some() || env::var_os("WAYLAND_DISPLAY").is_some();
    if !cfg!(feature = "gui") || !has_display || env::var_os("GLCODE_BENCH_NO_GUI").is_some() {
        return Ok(None);
    }
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let mut samples = Vec::new();
    for _ in 0..3 {
        let mut child = process::Command::new(&exe)
            .args(["gui", "--startup-probe"])
            .arg(dir)
            .env_remove("GLCODE_TRACE_STARTUP")
            .stdin(process::Stdio::null())
            .stdout(process::Stdio::piped())
            .stderr(process::Stdio::null())
            .spawn()
            .map_err(|e| format!("GUI startup probe: {e}"))?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(
                        "GUI startup probe did not reach its first frame within 30 s".into(),
                    );
                }
            }
        }
        let mut out = String::new();
        if let Some(mut so) = child.stdout.take() {
            use std::io::Read as _;
            let _ = so.read_to_string(&mut out);
        }
        let v = out
            .lines()
            .find_map(|l| l.strip_prefix("glcode-startup-probe first_frame_ms="))
            .and_then(|v| v.trim().parse::<f64>().ok())
            .ok_or("GUI startup probe printed no timing")?;
        samples.push(v);
    }
    Ok(samples[1..].iter().copied().reduce(f64::min))
}
