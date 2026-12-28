//! Workspace file scanner honoring `.gitignore`, large-file thresholds,
//! binary detection, and silent handling of unreadable directories.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Default threshold: text files > 10 MiB are not indexed.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// Configuration for scanning a workspace directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanConfig {
    /// Maximum file size in bytes to index (default: 10 MiB).
    pub max_file_bytes: u64,
    /// Directory names always skipped (e.g. `.git`, `target`, `node_modules`).
    pub excluded_dirs: Vec<String>,
    /// Whether to honor `.gitignore` patterns found under the workspace root.
    pub respect_gitignore: bool,
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            excluded_dirs: vec![
                ".git".to_string(),
                ".glcode".to_string(),
                ".idea".to_string(),
                "node_modules".to_string(),
                "target".to_string(),
                "vendor".to_string(),
                "__pycache__".to_string(),
                ".venv".to_string(),
            ],
            respect_gitignore: true,
        }
    }
}

/// Non-fatal diagnostic warning recorded during scanning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScanWarning {
    UnreadableDirectory {
        rel_path: String,
        reason: String,
    },
    UnreadableFile {
        rel_path: String,
        reason: String,
    },
    SkippedLargeFile {
        rel_path: String,
        size_bytes: u64,
        limit_bytes: u64,
    },
    SkippedBinaryFile {
        rel_path: String,
    },
}

/// A scanned candidate file ready for indexing.
#[derive(Debug, Clone)]
pub struct ScannedFile {
    /// Relative forward-slash path from workspace root (e.g. `internal/auth/service.go`).
    pub rel_path: String,
    /// Absolute path on disk.
    pub abs_path: PathBuf,
    /// File size in bytes.
    pub size_bytes: u64,
    /// UTF-8 file text (lossy-decoded only if valid non-binary).
    pub content: String,
}

/// Result of scanning a workspace.
#[derive(Debug, Default)]
pub struct ScanResult {
    pub files: Vec<ScannedFile>,
    /// All readable, non-excluded, non-ignored relative directory paths under workspace root.
    pub dirs: Vec<String>,
    pub warnings: Vec<ScanWarning>,
    pub skipped_large_files: usize,
    pub skipped_binary_files: usize,
    pub skipped_unreadable_dirs: usize,
}

/// Stat-only metadata for a candidate file discovered during a fast workspace walk.
#[derive(Debug, Clone)]
pub struct FileEntryMeta {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub size_bytes: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub mtime: Option<SystemTime>,
    pub ino: Option<u64>,
    pub ctime_nsec: Option<(i64, i64)>,
}

/// Result of a stat-only workspace manifest walk (zero source file reads).
#[derive(Debug, Default)]
pub struct ManifestResult {
    /// Candidate regular files within `config.max_file_bytes` (may still be binary).
    pub files: Vec<FileEntryMeta>,
    /// All non-ignored regular files (including oversized/binary) for exact watcher baselines.
    pub all_regular_files: Vec<FileEntryMeta>,
    /// All readable, non-excluded, non-ignored relative directory paths under workspace root.
    pub dirs: Vec<String>,
    pub warnings: Vec<ScanWarning>,
    pub skipped_large_files: usize,
    pub skipped_unreadable_dirs: usize,
}

/// One `.gitignore` line, compiled. `base_dir` is the directory of the `.gitignore` file.
#[derive(Debug, Clone)]
pub(crate) struct IgnoreRule {
    base_dir: String,
    matcher: globset::GlobMatcher,
    dir_only: bool,
    negated: bool,
}

/// Fast stat-only workspace walk honoring `.gitignore`, `excluded_dirs`, Docker Compose
/// bind-mount volume excludes, large-file thresholds, and unreadable directories.
/// Never reads source file contents.
pub fn scan_workspace_manifest(root: &Path, config: &ScanConfig) -> io::Result<ManifestResult> {
    let canonical_root = fs::canonicalize(root)?;
    let (excluded_names, excluded_rel_paths) = collect_excluded_sets(&canonical_root, config);
    let excluded_ref: HashSet<&str> = excluded_names.iter().map(String::as_str).collect();
    let excluded_rel_ref: HashSet<&str> = excluded_rel_paths.iter().map(String::as_str).collect();
    let mut result = ManifestResult::default();
    let mut rules = Vec::new();
    let mut warned_dirs = HashSet::new();

    walk_dir_manifest(
        &canonical_root,
        &canonical_root,
        config,
        &excluded_ref,
        &excluded_rel_ref,
        &mut rules,
        &mut warned_dirs,
        &mut result,
    );

    result.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    result.dirs.sort();
    Ok(result)
}

/// Scans `root` recursively according to `config`, reading non-binary UTF-8 files in parallel.
///
/// Guarantees:
/// - Files exceeding `config.max_file_bytes` are skipped without reading them into memory.
/// - Unreadable directories (e.g. Docker PostgreSQL volume with `000` permissions) are
///   skipped silently with at most one warning entry per directory path.
pub fn scan_workspace(root: &Path, config: &ScanConfig) -> io::Result<ScanResult> {
    let manifest = scan_workspace_manifest(root, config)?;
    let read_outcomes: Vec<(FileEntryMeta, io::Result<Option<String>>)> = manifest
        .files
        .into_par_iter()
        .map(|meta| {
            let res = read_text_file(&meta.abs_path);
            (meta, res)
        })
        .collect();

    let mut result = ScanResult {
        files: Vec::with_capacity(read_outcomes.len()),
        dirs: manifest.dirs,
        warnings: manifest.warnings,
        skipped_large_files: manifest.skipped_large_files,
        skipped_binary_files: 0,
        skipped_unreadable_dirs: manifest.skipped_unreadable_dirs,
    };

    for (meta, outcome) in read_outcomes {
        match outcome {
            Ok(Some(content)) => {
                result.files.push(ScannedFile {
                    rel_path: meta.rel_path,
                    abs_path: meta.abs_path,
                    size_bytes: meta.size_bytes,
                    content,
                });
            }
            Ok(None) => {
                result.skipped_binary_files += 1;
                result.warnings.push(ScanWarning::SkippedBinaryFile {
                    rel_path: meta.rel_path,
                });
            }
            Err(err) => {
                result.warnings.push(ScanWarning::UnreadableFile {
                    rel_path: meta.rel_path,
                    reason: err.to_string(),
                });
            }
        }
    }

    result.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(result)
}

pub(crate) fn collect_excluded_sets(
    canonical_root: &Path,
    config: &ScanConfig,
) -> (HashSet<String>, HashSet<String>) {
    let excluded_names: HashSet<String> = config.excluded_dirs.iter().cloned().collect();
    // Compose volumes are paths relative to the compose file (in the workspace root): exclude
    // exactly that directory, never every directory with the same name at any depth.
    let excluded_rel_paths: HashSet<String> = discover_compose_volume_excludes(canonical_root)
        .into_iter()
        .collect();
    (excluded_names, excluded_rel_paths)
}

fn is_db_or_data_container_path(container: &str) -> bool {
    let c = container.trim().to_ascii_lowercase();
    c.starts_with("/var/lib/mysql")
        || c.starts_with("/var/lib/mariadb")
        || c.starts_with("/var/lib/postgresql")
        || c.starts_with("/var/lib/postgres")
        || c.starts_with("/var/lib/redis")
        || c.starts_with("/var/lib/mongodb")
        || c.starts_with("/var/lib/clickhouse")
        || c.starts_with("/data/db")
        || c.starts_with("/bitnami/")
}

/// Discovers relative host bind-mount volume paths from root `compose.yaml` / `docker-compose.yml`
/// so database volume directories (e.g. `./pgdata:/var/lib/postgresql/data` or
/// `./docker/mariadb:/var/lib/mysql`) are auto-excluded.
pub(crate) fn discover_compose_volume_excludes(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for name in [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yml",
        "docker-compose.yaml",
    ] {
        let p = root.join(name);
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        let mut in_volumes = false;
        let mut vol_indent = 0usize;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            if trimmed == "volumes:" {
                in_volumes = true;
                vol_indent = indent;
                continue;
            }
            if in_volumes {
                if indent <= vol_indent && !trimmed.starts_with('-') {
                    in_volumes = false;
                    continue;
                }
                if let Some(item) = trimmed.strip_prefix('-') {
                    let spec = item.trim().trim_matches(|c| c == '"' || c == '\'');
                    if let Some((host, container)) = spec.split_once(':') {
                        let host = host.trim();
                        if host.starts_with("./") || host.starts_with(".\\") {
                            let rel = host
                                .trim_start_matches("./")
                                .trim_start_matches(".\\")
                                .trim_end_matches('/')
                                .replace('\\', "/");
                            // Only database/data volumes: `./src:/app` mounts source code that
                            // must stay indexed.
                            if !rel.is_empty()
                                && rel != "."
                                && is_db_or_data_container_path(container)
                            {
                                out.push(rel);
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

pub(crate) fn system_time_to_unix(t: Option<SystemTime>) -> (i64, u32) {
    match t {
        Some(st) => match st.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
            Err(_) => (0, 0),
        },
        None => (0, 0),
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_dir_manifest(
    root: &Path,
    dir: &Path,
    config: &ScanConfig,
    excluded: &HashSet<&str>,
    excluded_rel: &HashSet<&str>,
    rules: &mut Vec<IgnoreRule>,
    warned_dirs: &mut HashSet<String>,
    result: &mut ManifestResult,
) {
    let rel_dir = to_rel_slash(root, dir);

    let read_dir = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => {
            if warned_dirs.insert(rel_dir.clone()) {
                result.skipped_unreadable_dirs += 1;
                result.warnings.push(ScanWarning::UnreadableDirectory {
                    rel_path: if rel_dir.is_empty() {
                        ".".to_string()
                    } else {
                        rel_dir
                    },
                    reason: err.to_string(),
                });
            }
            return;
        }
    };
    if !rel_dir.is_empty() {
        result.dirs.push(rel_dir.clone());
    }

    let prev_rule_len = rules.len();
    if config.respect_gitignore {
        let gitignore_path = dir.join(".gitignore");
        if let Ok(text) = fs::read_to_string(&gitignore_path) {
            parse_gitignore(&rel_dir, &text, rules);
        }
    }

    let mut entries: Vec<PathBuf> = Vec::new();
    for entry_res in read_dir {
        match entry_res {
            Ok(entry) => entries.push(entry.path()),
            Err(err) => {
                if warned_dirs.insert(rel_dir.clone()) {
                    result.skipped_unreadable_dirs += 1;
                    result.warnings.push(ScanWarning::UnreadableDirectory {
                        rel_path: rel_dir.clone(),
                        reason: err.to_string(),
                    });
                }
            }
        }
    }

    for path in entries {
        let file_name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n,
            None => continue,
        };

        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(err) => {
                let rel = to_rel_slash(root, &path);
                result.warnings.push(ScanWarning::UnreadableFile {
                    rel_path: rel,
                    reason: err.to_string(),
                });
                continue;
            }
        };

        // Do not follow symlinks blindly to prevent cycles.
        if meta.file_type().is_symlink() {
            continue;
        }

        let rel_path = to_rel_slash(root, &path);

        if meta.is_dir() {
            if excluded.contains(file_name)
                || excluded_rel.contains(rel_path.as_str())
                || is_ignored(&rel_path, true, rules)
            {
                continue;
            }
            walk_dir_manifest(
                root,
                &path,
                config,
                excluded,
                excluded_rel,
                rules,
                warned_dirs,
                result,
            );
        } else if meta.is_file() {
            if is_ignored(&rel_path, false, rules) {
                continue;
            }
            let size_bytes = meta.len();
            let mtime = meta.modified().ok();
            let (mtime_secs, mtime_nanos) = system_time_to_unix(mtime);
            #[cfg(unix)]
            let (ino, ctime_nsec) = {
                use std::os::unix::fs::MetadataExt;
                (Some(meta.ino()), Some((meta.ctime(), meta.ctime_nsec())))
            };
            #[cfg(not(unix))]
            let (ino, ctime_nsec) = (None, None);

            let entry_meta = FileEntryMeta {
                rel_path: rel_path.clone(),
                abs_path: path,
                size_bytes,
                mtime_secs,
                mtime_nanos,
                mtime,
                ino,
                ctime_nsec,
            };
            result.all_regular_files.push(entry_meta.clone());

            if size_bytes > config.max_file_bytes {
                result.skipped_large_files += 1;
                result.warnings.push(ScanWarning::SkippedLargeFile {
                    rel_path,
                    size_bytes,
                    limit_bytes: config.max_file_bytes,
                });
                continue;
            }
            result.files.push(entry_meta);
        }
    }

    rules.truncate(prev_rule_len);
}

pub(crate) fn read_text_file(path: &Path) -> io::Result<Option<String>> {
    let mut file = fs::File::open(path)?;
    let mut probe = [0u8; 8192];
    let n = file.read(&mut probe)?;
    if probe[..n].contains(&0u8) {
        return Ok(None);
    }

    let mut bytes = Vec::with_capacity(n);
    bytes.extend_from_slice(&probe[..n]);
    file.read_to_end(&mut bytes)?;

    if bytes.iter().skip(n).take(8192).any(|&b| b == 0) {
        return Ok(None);
    }

    match String::from_utf8(bytes) {
        Ok(s) => Ok(Some(s)),
        Err(err) => Ok(Some(String::from_utf8_lossy(err.as_bytes()).into_owned())),
    }
}

pub(crate) fn to_rel_slash(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let mut out = String::new();
    for (idx, comp) in rel.components().enumerate() {
        if idx > 0 {
            out.push('/');
        }
        out.push_str(&comp.as_os_str().to_string_lossy());
    }
    out
}

/// Parses `.gitignore` text with git's semantics (gitignore(5)):
/// - a pattern with a `/` at the start or in the middle is relative to the `.gitignore`'s
///   directory (`/build` ignores only the top-level `build`, not `src/lib/build`);
///   otherwise it matches at any depth below it;
/// - `*` and `?` do not match `/`, `**` matches across directories, `[...]` classes work;
/// - a trailing `/` matches directories only, a leading `!` re-includes, `\#`/`\!` escape.
pub(crate) fn parse_gitignore(base_dir: &str, text: &str, rules: &mut Vec<IgnoreRule>) {
    for raw_line in text.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (negated, rest) = match line.strip_prefix('!') {
            Some(r) => (true, r),
            None => (false, line.strip_prefix('\\').unwrap_or(line)),
        };
        let (dir_only, pat) = match rest.strip_suffix('/') {
            Some(p) => (true, p),
            None => (false, rest),
        };
        if pat.is_empty() {
            continue;
        }
        let anchored = pat.contains('/');
        let pat = pat.trim_start_matches('/');
        let glob = if anchored || pat.starts_with("**/") {
            pat.to_string()
        } else {
            format!("**/{pat}")
        };
        let Ok(compiled) = globset::GlobBuilder::new(&glob)
            .literal_separator(true)
            .backslash_escape(true)
            .build()
        else {
            continue;
        };
        rules.push(IgnoreRule {
            base_dir: base_dir.to_string(),
            matcher: compiled.compile_matcher(),
            dir_only,
            negated,
        });
    }
}

/// `true` when `rel_path` (workspace-relative, `/`-separated) is ignored by `rules` (applied
/// in order; the last matching rule wins, so `!` can re-include).
pub(crate) fn is_ignored(rel_path: &str, is_dir: bool, rules: &[IgnoreRule]) -> bool {
    let mut ignored = false;
    for rule in rules {
        if rule.dir_only && !is_dir {
            continue;
        }
        let sub_path = if rule.base_dir.is_empty() {
            rel_path
        } else if let Some(s) = rel_path
            .strip_prefix(&rule.base_dir)
            .and_then(|s| s.strip_prefix('/'))
        {
            s
        } else {
            continue;
        };
        if rule.matcher.is_match(sub_path) {
            ignored = !rule.negated;
        }
    }
    ignored
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(text: &str) -> Vec<IgnoreRule> {
        let mut r = Vec::new();
        parse_gitignore("", text, &mut r);
        r
    }

    #[test]
    fn gitignore_semantics_match_git() {
        let r = rules("*.log\n/build\ndocs/*.md\n*.py[cod]\n**/tmp\n!keep.log\nnode_modules/\n");
        assert!(is_ignored("app.log", false, &r));
        assert!(is_ignored("deep/dir/app.log", false, &r));
        assert!(!is_ignored("keep.log", false, &r), "negation re-includes");
        // Anchored: only the top-level build directory.
        assert!(is_ignored("build", true, &r));
        assert!(!is_ignored("src/lib/build", true, &r));
        // `*` does not cross `/`.
        assert!(is_ignored("docs/a.md", false, &r));
        assert!(!is_ignored("docs/a/b.md", false, &r));
        // Character classes.
        assert!(is_ignored("m.pyc", false, &r));
        assert!(!is_ignored("m.py", false, &r));
        // `**/x` also matches at the root; directory-only rules skip files.
        assert!(is_ignored("tmp", true, &r));
        assert!(is_ignored("node_modules", true, &r));
        assert!(!is_ignored("node_modules", false, &r));
    }

    #[test]
    fn nested_gitignore_is_relative_to_its_directory() {
        let mut r = Vec::new();
        parse_gitignore("web", "/dist\n", &mut r);
        assert!(is_ignored("web/dist", true, &r));
        assert!(!is_ignored("dist", true, &r));
        assert!(!is_ignored("web/src/dist", true, &r));
    }
}
