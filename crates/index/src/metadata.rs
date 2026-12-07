//! Project metadata index: Go modules (`go.mod` / `go.work`), GoLand-style gutter
//! `RunLineMarker` descriptors, and `.glcode/run/*.toml` configuration generation
//!.

use serde::{Deserialize, Serialize};

use crate::frameworks::{
    Ci3Reference, Ci4TypeHint, EndpointRecord, FrameworkInspection, SwooleServerInfo,
};
use crate::symbols::{FileExtraction, Language, SymbolKind};
use crate::trigram::FileId;

/// Parsed `go.mod` metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoModuleInfo {
    /// Relative directory containing `go.mod` (`""` for workspace root).
    pub rel_dir: String,
    pub module_path: String,
    pub go_version: Option<String>,
}

/// Parsed `go.work` workspace roots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoWorkspaceInfo {
    pub go_version: Option<String>,
    pub use_dirs: Vec<String>,
}

/// Kind of runnable gutter line marker (clean-room equivalent of IntelliJ `RunLineMarkerContributor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RunMarkerKind {
    GoMain,
    GoTest,
    GoSubtest,
    GoBenchmark,
    GoFuzz,
    GoExample,
    RustMain,
    RustTest,
    PyTest,
    JsTest,
    PhpTest,
    SparkServe,
    SwooleServer,
    DockerComposeService,
}

impl RunMarkerKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::GoMain => "go-main",
            Self::GoTest => "go-test",
            Self::GoSubtest => "go-subtest",
            Self::GoBenchmark => "go-bench",
            Self::GoFuzz => "go-fuzz",
            Self::GoExample => "go-example",
            Self::RustMain => "rust-main",
            Self::RustTest => "rust-test",
            Self::PyTest => "pytest",
            Self::JsTest => "js-test",
            Self::PhpTest => "php-test",
            Self::SparkServe => "ci4-spark",
            Self::SwooleServer => "swoole",
            Self::DockerComposeService => "compose",
        }
    }

    pub fn to_u8(self) -> u8 {
        match self {
            Self::GoMain => 1,
            Self::GoTest => 2,
            Self::GoSubtest => 3,
            Self::GoBenchmark => 4,
            Self::GoFuzz => 5,
            Self::GoExample => 6,
            Self::RustMain => 7,
            Self::RustTest => 8,
            Self::PyTest => 9,
            Self::JsTest => 10,
            Self::PhpTest => 11,
            Self::SparkServe => 12,
            Self::SwooleServer => 13,
            Self::DockerComposeService => 14,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::GoMain,
            2 => Self::GoTest,
            3 => Self::GoSubtest,
            4 => Self::GoBenchmark,
            5 => Self::GoFuzz,
            6 => Self::GoExample,
            7 => Self::RustMain,
            8 => Self::RustTest,
            9 => Self::PyTest,
            10 => Self::JsTest,
            11 => Self::PhpTest,
            12 => Self::SparkServe,
            13 => Self::SwooleServer,
            14 => Self::DockerComposeService,
            _ => Self::GoTest,
        }
    }
}

/// A gutter action descriptor anchored to a specific line in a source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunLineMarker {
    /// Stable ID suitable for CLI execution or `.glcode/run/*.toml`.
    pub id: String,
    pub file_id: FileId,
    pub rel_path: String,
    /// Relative directory of the package/target (`"."` or `"./internal/auth"`).
    pub package_dir: String,
    /// 1-based editor gutter line.
    pub line: u32,
    pub kind: RunMarkerKind,
    /// Human-readable label shown in gutter menu.
    pub display_name: String,
    /// Exact `-run` or `-bench` regex filter for `go test` (if applicable).
    pub test_filter: Option<String>,
    /// Command tokens that execute this target (e.g. `["go", "test", "-json", "-run", "^TestFoo$", "./internal/auth"]`).
    pub command: Vec<String>,
}

/// Aggregated project metadata (index layer 3).
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct ProjectMetadata {
    pub go_modules: Vec<GoModuleInfo>,
    pub go_workspace: Option<GoWorkspaceInfo>,
    pub run_markers: Vec<RunLineMarker>,
    pub endpoints: Vec<EndpointRecord>,
    pub framework_inspections: Vec<FrameworkInspection>,
    pub ci3_refs: Vec<Ci3Reference>,
    pub ci4_hints: Vec<Ci4TypeHint>,
    pub swoole_servers: Vec<SwooleServerInfo>,
}

/// Parses a `go.mod` file for module path and Go toolchain version.
pub fn parse_go_mod(rel_path: &str, content: &str) -> Option<GoModuleInfo> {
    let mut module_path = None;
    let mut go_version = None;
    for raw_line in content.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if let Some(rest) = line.strip_prefix("module ") {
            let trimmed = rest.trim().trim_matches('"');
            if !trimmed.is_empty() {
                module_path = Some(trimmed.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("go ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                go_version = Some(trimmed.to_string());
            }
        }
    }

    let rel_dir = rel_path
        .rsplit_once('/')
        .map(|(dir, _)| dir.to_string())
        .unwrap_or_default();

    module_path.map(|mp| GoModuleInfo {
        rel_dir,
        module_path: mp,
        go_version,
    })
}

/// Parses a `go.work` file for workspace `use` directories.
pub fn parse_go_work(content: &str) -> GoWorkspaceInfo {
    let mut go_version = None;
    let mut use_dirs = Vec::new();
    let mut in_use_block = false;

    for raw_line in content.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if in_use_block {
            if line == ")" {
                in_use_block = false;
                continue;
            }
            use_dirs.push(line.trim_matches('"').to_string());
            continue;
        }
        if let Some(rest) = line.strip_prefix("go ") {
            go_version = Some(rest.trim().to_string());
        } else if line.starts_with("use (") || line == "use(" {
            in_use_block = true;
        } else if let Some(rest) = line.strip_prefix("use ") {
            use_dirs.push(rest.trim().trim_matches('"').to_string());
        }
    }

    GoWorkspaceInfo {
        go_version,
        use_dirs,
    }
}

/// Builds GoLand-equivalent gutter `RunLineMarker` entries from a Go file's extraction.
pub fn build_go_run_markers(
    file_id: FileId,
    rel_path: &str,
    extraction: &FileExtraction,
) -> Vec<RunLineMarker> {
    let mut markers = Vec::new();
    let pkg_dir = match rel_path.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => format!("./{dir}"),
        _ => ".".to_string(),
    };

    if let Some(main_line) = extraction.has_go_main {
        markers.push(RunLineMarker {
            id: format!("go:main:{pkg_dir}"),
            file_id,
            rel_path: rel_path.to_string(),
            package_dir: pkg_dir.clone(),
            line: main_line,
            kind: RunMarkerKind::GoMain,
            display_name: format!("Run main ({pkg_dir})"),
            test_filter: None,
            command: vec!["go".into(), "run".into(), pkg_dir.clone()],
        });
    }

    for sym in &extraction.symbols {
        match sym.kind {
            SymbolKind::Test | SymbolKind::Example => {
                let filter = format!("^{}$", escape_go_regex(&sym.name));
                let kind = if sym.kind == SymbolKind::Test {
                    RunMarkerKind::GoTest
                } else {
                    RunMarkerKind::GoExample
                };
                markers.push(RunLineMarker {
                    id: format!("go:test:{pkg_dir}:{}", sym.name),
                    file_id,
                    rel_path: rel_path.to_string(),
                    package_dir: pkg_dir.clone(),
                    line: sym.line,
                    kind,
                    display_name: format!("Run {}", sym.name),
                    test_filter: Some(filter.clone()),
                    command: vec![
                        "go".into(),
                        "test".into(),
                        "-json".into(),
                        "-run".into(),
                        filter,
                        pkg_dir.clone(),
                    ],
                });
            }
            SymbolKind::Benchmark => {
                let filter = format!("^{}$", escape_go_regex(&sym.name));
                markers.push(RunLineMarker {
                    id: format!("go:bench:{pkg_dir}:{}", sym.name),
                    file_id,
                    rel_path: rel_path.to_string(),
                    package_dir: pkg_dir.clone(),
                    line: sym.line,
                    kind: RunMarkerKind::GoBenchmark,
                    display_name: format!("Bench {}", sym.name),
                    test_filter: Some(filter.clone()),
                    command: vec![
                        "go".into(),
                        "test".into(),
                        "-json".into(),
                        "-run".into(),
                        "^$".into(),
                        "-bench".into(),
                        filter,
                        pkg_dir.clone(),
                    ],
                });
            }
            SymbolKind::Fuzz => {
                let filter = format!("^{}$", escape_go_regex(&sym.name));
                markers.push(RunLineMarker {
                    id: format!("go:fuzz:{pkg_dir}:{}", sym.name),
                    file_id,
                    rel_path: rel_path.to_string(),
                    package_dir: pkg_dir.clone(),
                    line: sym.line,
                    kind: RunMarkerKind::GoFuzz,
                    display_name: format!("Fuzz {}", sym.name),
                    test_filter: Some(filter.clone()),
                    command: vec![
                        "go".into(),
                        "test".into(),
                        "-json".into(),
                        "-run".into(),
                        filter.clone(),
                        "-fuzz".into(),
                        filter,
                        pkg_dir.clone(),
                    ],
                });
            }
            _ => {}
        }
    }

    for sub in &extraction.go_subtests {
        let norm_sub = normalize_go_subtest_name(&sub.subtest_name);
        let filter = format!(
            "^{}$/^{}$",
            escape_go_regex(&sub.parent_test),
            escape_go_regex(&norm_sub)
        );
        let tag = if sub.is_table_driven {
            "table"
        } else {
            "subtest"
        };
        markers.push(RunLineMarker {
            id: format!("go:subtest:{pkg_dir}:{}/{}", sub.parent_test, norm_sub),
            file_id,
            rel_path: rel_path.to_string(),
            package_dir: pkg_dir.clone(),
            line: sub.line,
            kind: RunMarkerKind::GoSubtest,
            display_name: format!("Run {}/{} ({tag})", sub.parent_test, sub.subtest_name),
            test_filter: Some(filter.clone()),
            command: vec![
                "go".into(),
                "test".into(),
                "-json".into(),
                "-run".into(),
                filter,
                pkg_dir.clone(),
            ],
        });
    }

    markers.sort_by(|a, b| a.line.cmp(&b.line).then_with(|| a.id.cmp(&b.id)));
    markers
}

/// Builds polyglot gutter RunLineMarker entries for Rust, Python, PHP, TS/JS, and Swoole files.
pub fn build_polyglot_run_markers(
    file_id: FileId,
    rel_path: &str,
    lang: Language,
    symbols: &[crate::symbols::SymbolRecord],
) -> Vec<RunLineMarker> {
    let mut markers = Vec::new();
    let pkg_dir = match rel_path.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => format!("./{dir}"),
        _ => ".".to_string(),
    };

    match lang {
        Language::Rust => {
            for sym in symbols {
                if sym.kind == SymbolKind::Function && sym.name == "main" {
                    // `build.rs` is not runnable; binaries under `src/bin/` and examples need
                    // `--bin` / `--example` or `cargo run` picks a different target.
                    let stem = std::path::Path::new(rel_path)
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let mut command: Vec<String> = vec!["cargo".into(), "run".into()];
                    if rel_path.ends_with("build.rs") {
                        continue;
                    } else if rel_path.contains("examples/") {
                        command.extend(["--example".into(), stem]);
                    } else if rel_path.contains("src/bin/") {
                        let bin = if stem == "main" {
                            std::path::Path::new(rel_path)
                                .parent()
                                .and_then(|p| p.file_name())
                                .map(|s| s.to_string_lossy().into_owned())
                                .unwrap_or(stem)
                        } else {
                            stem
                        };
                        command.extend(["--bin".into(), bin]);
                    }
                    markers.push(RunLineMarker {
                        id: format!("rust:main:{rel_path}"),
                        file_id,
                        rel_path: rel_path.to_string(),
                        package_dir: pkg_dir.clone(),
                        line: sym.line,
                        kind: RunMarkerKind::RustMain,
                        display_name: format!("Run Rust main ({rel_path})"),
                        test_filter: None,
                        command,
                    });
                } else if sym.kind == SymbolKind::Test {
                    markers.push(RunLineMarker {
                        id: format!("rust:test:{rel_path}:{}", sym.name),
                        file_id,
                        rel_path: rel_path.to_string(),
                        package_dir: pkg_dir.clone(),
                        line: sym.line,
                        kind: RunMarkerKind::RustTest,
                        display_name: format!("Run test {}", sym.name),
                        test_filter: Some(sym.name.clone()),
                        // A name filter, not `--exact`: `--exact` needs the full module
                        // path (`tests::name`), so tests inside `mod tests` ran 0 tests and
                        // reported success.
                        command: vec!["cargo".into(), "test".into(), sym.name.clone()],
                    });
                }
            }
        }
        Language::Python => {
            for sym in symbols {
                if sym.kind == SymbolKind::Function && sym.name.starts_with("test_") {
                    markers.push(RunLineMarker {
                        id: format!("pytest:{rel_path}:{}", sym.name),
                        file_id,
                        rel_path: rel_path.to_string(),
                        package_dir: pkg_dir.clone(),
                        line: sym.line,
                        kind: RunMarkerKind::PyTest,
                        display_name: format!("Run pytest {}", sym.name),
                        test_filter: Some(sym.name.clone()),
                        command: vec!["pytest".into(), format!("{rel_path}::{}", sym.name)],
                    });
                }
            }
        }
        Language::Php => {
            for sym in symbols {
                if matches!(sym.kind, SymbolKind::Method | SymbolKind::Function)
                    && sym.name.starts_with("test")
                {
                    markers.push(RunLineMarker {
                        id: format!("phpunit:{rel_path}:{}", sym.name),
                        file_id,
                        rel_path: rel_path.to_string(),
                        package_dir: pkg_dir.clone(),
                        line: sym.line,
                        kind: RunMarkerKind::PhpTest,
                        display_name: format!("Run PHPUnit {}", sym.name),
                        test_filter: Some(sym.name.clone()),
                        command: vec![
                            "vendor/bin/phpunit".into(),
                            "--filter".into(),
                            sym.name.clone(),
                            rel_path.to_string(),
                        ],
                    });
                }
            }
        }
        _ => {}
    }

    markers
}

/// Go's `testing` package rewrites spaces in subtest names to underscores `_`.
pub fn normalize_go_subtest_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .collect()
}

/// Escapes regex metacharacters for `go test -run <regexp>`.
pub fn escape_go_regex(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if matches!(
            c,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Renders a `.glcode/run/*.toml` run configuration.
pub fn render_run_config_toml(marker: &RunLineMarker) -> String {
    let args_list: Vec<String> = marker
        .command
        .iter()
        .skip(1)
        .map(|a| format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\"")))
        .collect();
    let program = marker.command.first().map(|s| s.as_str()).unwrap_or("go");

    format!(
        "# Generated by GLCode\n\
         id = \"{}\"\n\
         name = \"{}\"\n\
         kind = \"{}\"\n\
         program = \"{}\"\n\
         args = [{}]\n\
         working_dir = \"{}\"\n\
         source_file = \"{}\"\n\
         source_line = {}\n",
        marker.id.replace('"', "\\\""),
        marker.display_name.replace('"', "\\\""),
        marker.kind.label(),
        program,
        args_list.join(", "),
        marker.package_dir,
        marker.rel_path,
        marker.line,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_go_mod_and_go_work() {
        let gm = parse_go_mod("go.mod", "module example.com/app\n\ngo 1.24\n").unwrap();
        assert_eq!(gm.module_path, "example.com/app");
        assert_eq!(gm.go_version.as_deref(), Some("1.24"));
        assert_eq!(gm.rel_dir, "");

        let gw = parse_go_work("go 1.24\n\nuse (\n\t./svc-a\n\t./svc-b\n)\n");
        assert_eq!(gw.use_dirs, vec!["./svc-a", "./svc-b"]);
    }

    #[test]
    fn escapes_subtest_filter_like_go_testing() {
        assert_eq!(normalize_go_subtest_name("valid user"), "valid_user");
        assert_eq!(escape_go_regex("a+b(1)"), "a\\+b\\(1\\)");
    }
}
