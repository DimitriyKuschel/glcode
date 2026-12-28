//! Debounced workspace file watcher for incremental re-indexing.
//!
//! Tracks `(size, mtime, ino, ctime)` metadata snapshots across workspace files and
//! directories using stat-only walks (never reading file contents), honoring
//! `excluded_dirs`, Docker Compose bind-mount excludes, and `.gitignore` rules.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::scanner::{
    collect_excluded_sets, is_ignored, parse_gitignore, to_rel_slash, IgnoreRule, ManifestResult,
    ScanConfig,
};

/// Detected filesystem change set after debouncing.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchDelta {
    pub created: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_dirs: Vec<String>,
    pub is_mass_change: bool,
}

impl WatchDelta {
    pub fn is_empty(&self) -> bool {
        self.created.is_empty()
            && self.modified.is_empty()
            && self.deleted.is_empty()
            && self.added_dirs.is_empty()
            && self.removed_dirs.is_empty()
    }

    pub fn dirs_changed(&self) -> bool {
        !self.added_dirs.is_empty() || !self.removed_dirs.is_empty()
    }

    /// Coalesces `other` (a newer delta) into `self` cleanly.
    pub fn merge(&mut self, other: WatchDelta) {
        let mut created: BTreeSet<String> = self.created.iter().cloned().collect();
        let mut modified: BTreeSet<String> = self.modified.iter().cloned().collect();
        let mut deleted: BTreeSet<String> = self.deleted.iter().cloned().collect();

        for p in other.created {
            if deleted.remove(&p) {
                modified.insert(p);
            } else {
                created.insert(p);
            }
        }
        for p in other.modified {
            if !created.contains(&p) {
                deleted.remove(&p);
                modified.insert(p);
            }
        }
        for p in other.deleted {
            modified.remove(&p);
            if !created.remove(&p) {
                deleted.insert(p);
            }
        }

        let mut added_dirs: BTreeSet<String> = self.added_dirs.iter().cloned().collect();
        let mut removed_dirs: BTreeSet<String> = self.removed_dirs.iter().cloned().collect();
        for d in other.added_dirs {
            if !removed_dirs.remove(&d) {
                added_dirs.insert(d);
            }
        }
        for d in other.removed_dirs {
            if !added_dirs.remove(&d) {
                removed_dirs.insert(d);
            }
        }

        self.created = created.into_iter().collect();
        self.modified = modified.into_iter().collect();
        self.deleted = deleted.into_iter().collect();
        self.added_dirs = added_dirs.into_iter().collect();
        self.removed_dirs = removed_dirs.into_iter().collect();
        let total = self.created.len() + self.modified.len() + self.deleted.len();
        self.is_mass_change = self.is_mass_change || other.is_mass_change || total >= 50;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    mtime: Option<SystemTime>,
    ino: Option<u64>,
    ctime_nsec: Option<(i64, i64)>,
}

impl FileStamp {
    fn from_meta(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        let (ino, ctime_nsec) = {
            use std::os::unix::fs::MetadataExt;
            (Some(meta.ino()), Some((meta.ctime(), meta.ctime_nsec())))
        };
        #[cfg(not(unix))]
        let (ino, ctime_nsec) = (None, None);
        Self {
            size: meta.len(),
            mtime: meta.modified().ok(),
            ino,
            ctime_nsec,
        }
    }
}

#[derive(Default)]
struct Snapshot {
    files: HashMap<String, FileStamp>,
    dirs: HashSet<String>,
}

/// Cross-platform debounced watcher feeding `WorkspaceIndex::apply_delta` / `refresh`.
#[derive(Clone)]
pub struct WorkspaceWatcher {
    root: PathBuf,
    debounce: Duration,
    mass_change_threshold: usize,
    last_poll: Option<Instant>,
    stamps: HashMap<String, FileStamp>,
    dirs: HashSet<String>,
    /// `false` until a baseline exists ([`Self::unseeded`]): polls report nothing instead of
    /// the whole tree as "created".
    seeded: bool,
}

impl WorkspaceWatcher {
    /// A watcher without a baseline (used while the workspace is verified in the background):
    /// [`Self::poll_now`] is a no-op until [`Self::resync`] or replacement by a seeded watcher.
    pub fn unseeded(root: PathBuf, debounce: Duration) -> Self {
        let canonical = fs::canonicalize(&root).unwrap_or(root);
        Self {
            root: canonical,
            debounce,
            mass_change_threshold: 50,
            last_poll: None,
            stamps: HashMap::new(),
            dirs: HashSet::new(),
            seeded: false,
        }
    }

    /// Whether this watcher has a baseline to compare against.
    pub fn is_seeded(&self) -> bool {
        self.seeded
    }

    /// Whether the baseline has `rel`: a file the scan tracks (not ignored or excluded).
    pub fn tracks_file(&self, rel: &str) -> bool {
        self.stamps.contains_key(rel)
    }

    pub fn new(root: PathBuf, debounce: Duration) -> Self {
        Self::with_config(root, debounce, &ScanConfig::default())
    }

    pub fn with_config(root: PathBuf, debounce: Duration, cfg: &ScanConfig) -> Self {
        let canonical = fs::canonicalize(&root).unwrap_or(root);
        let snap = snapshot_workspace(&canonical, cfg);
        Self {
            root: canonical,
            debounce,
            mass_change_threshold: 50,
            last_poll: None,
            stamps: snap.files,
            dirs: snap.dirs,
            seeded: true,
        }
    }

    /// Builds a watcher baseline directly from a [`ManifestResult`] already collected during
    /// indexing, avoiding a redundant full-workspace filesystem walk at startup.
    pub fn from_manifest(root: PathBuf, debounce: Duration, manifest: &ManifestResult) -> Self {
        let canonical = fs::canonicalize(&root).unwrap_or(root);
        let mut stamps = HashMap::with_capacity(manifest.all_regular_files.len());
        for f in &manifest.all_regular_files {
            stamps.insert(
                f.rel_path.clone(),
                FileStamp {
                    size: f.size_bytes,
                    mtime: f.mtime,
                    ino: f.ino,
                    ctime_nsec: f.ctime_nsec,
                },
            );
        }
        let dirs: HashSet<String> = manifest.dirs.iter().cloned().collect();
        Self {
            root: canonical,
            debounce,
            mass_change_threshold: 50,
            last_poll: None,
            stamps,
            dirs,
            seeded: true,
        }
    }

    /// Canonical workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Absolute paths of the root and every tracked (non-ignored) directory: what a native
    /// file-system notifier needs to watch, non-recursively.
    pub fn watch_dirs(&self) -> Vec<PathBuf> {
        std::iter::once(self.root.clone())
            .chain(self.dirs.iter().map(|d| self.root.join(d)))
            .collect()
    }

    /// Re-captures the current on-disk baseline without emitting a delta (used after IDE-initiated writes).
    pub fn resync(&mut self, cfg: &ScanConfig) {
        let snap = snapshot_workspace(&self.root, cfg);
        self.stamps = snap.files;
        self.dirs = snap.dirs;
        self.seeded = true;
        self.last_poll = Some(Instant::now());
    }

    /// Updates a single file's cached stamp in O(1) after an IDE-initiated save.
    pub fn record_file(&mut self, rel: &str) {
        let abs = self.root.join(rel);
        match fs::symlink_metadata(&abs) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                self.stamps
                    .insert(rel.to_string(), FileStamp::from_meta(&meta));
            }
            _ => {
                self.stamps.remove(rel);
            }
        }
    }

    /// Polls for changes respecting the debounce interval (returns empty delta if called sooner).
    pub fn poll_changes(&mut self, cfg: &ScanConfig) -> WatchDelta {
        if let Some(last) = self.last_poll {
            if last.elapsed() < self.debounce {
                return WatchDelta::default();
            }
        }
        self.poll_now(cfg)
    }

    /// Immediately computes the filesystem delta against the last snapshot.
    pub fn poll_now(&mut self, cfg: &ScanConfig) -> WatchDelta {
        self.last_poll = Some(Instant::now());
        if !self.seeded {
            return WatchDelta::default();
        }
        let current = snapshot_workspace(&self.root, cfg);
        let mut delta = WatchDelta::default();

        for (path, stamp) in &current.files {
            match self.stamps.get(path) {
                None => delta.created.push(path.clone()),
                Some(prev) if prev != stamp => delta.modified.push(path.clone()),
                _ => {}
            }
        }
        for path in self.stamps.keys() {
            if !current.files.contains_key(path) {
                delta.deleted.push(path.clone());
            }
        }
        for dir in &current.dirs {
            if !self.dirs.contains(dir) {
                delta.added_dirs.push(dir.clone());
            }
        }
        for dir in &self.dirs {
            if !current.dirs.contains(dir) {
                delta.removed_dirs.push(dir.clone());
            }
        }
        delta.created.sort();
        delta.modified.sort();
        delta.deleted.sort();
        delta.added_dirs.sort();
        delta.removed_dirs.sort();
        let total = delta.created.len() + delta.modified.len() + delta.deleted.len();
        delta.is_mass_change = total >= self.mass_change_threshold;
        self.stamps = current.files;
        self.dirs = current.dirs;
        delta
    }
}

fn snapshot_workspace(root: &Path, cfg: &ScanConfig) -> Snapshot {
    let (excluded_names, excluded_rel_paths) = collect_excluded_sets(root, cfg);
    let excluded: HashSet<&str> = excluded_names.iter().map(String::as_str).collect();
    let excluded_rel: HashSet<&str> = excluded_rel_paths.iter().map(String::as_str).collect();
    let mut rules = Vec::new();
    let mut snap = Snapshot::default();
    collect_dir(
        root,
        root,
        cfg,
        &excluded,
        &excluded_rel,
        &mut rules,
        &mut snap,
    );
    snap
}

fn collect_dir(
    root: &Path,
    dir: &Path,
    cfg: &ScanConfig,
    excluded: &HashSet<&str>,
    excluded_rel: &HashSet<&str>,
    rules: &mut Vec<IgnoreRule>,
    snap: &mut Snapshot,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let rel_dir = to_rel_slash(root, dir);
    if !rel_dir.is_empty() {
        snap.dirs.insert(rel_dir.clone());
    }

    let prev_rule_len = rules.len();
    if cfg.respect_gitignore {
        let gitignore_path = dir.join(".gitignore");
        if let Ok(text) = fs::read_to_string(&gitignore_path) {
            parse_gitignore(&rel_dir, &text, rules);
        }
    }

    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = to_rel_slash(root, &path);
        if meta.is_dir() {
            if excluded.contains(name)
                || excluded_rel.contains(rel.as_str())
                || is_ignored(&rel, true, rules)
            {
                continue;
            }
            collect_dir(root, &path, cfg, excluded, excluded_rel, rules, snap);
        } else if meta.is_file() {
            if is_ignored(&rel, false, rules) {
                continue;
            }
            // Stat ALL non-ignored regular files (including binary / >max_file_bytes) without reading
            // their content so Git status changes on non-text files are still detected immediately.
            snap.files.insert(rel, FileStamp::from_meta(&meta));
        }
    }

    rules.truncate(prev_rule_len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_create_modify_and_delete() {
        let tmp = std::env::temp_dir().join(format!("glcode-watch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("a.go"), "package main\n").unwrap();

        let cfg = ScanConfig::default();
        let mut watcher = WorkspaceWatcher::new(tmp.clone(), Duration::from_millis(1));
        assert!(watcher.poll_now(&cfg).is_empty());

        fs::write(tmp.join("b.go"), "package main\n// new\n").unwrap();
        fs::write(tmp.join("a.go"), "package main\n// edited longer content\n").unwrap();
        let d1 = watcher.poll_now(&cfg);
        assert_eq!(d1.created, vec!["b.go"]);
        assert_eq!(d1.modified, vec!["a.go"]);

        fs::remove_file(tmp.join("b.go")).unwrap();
        let d2 = watcher.poll_now(&cfg);
        assert_eq!(d2.deleted, vec!["b.go"]);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn detects_empty_dirs_binary_files_and_honors_gitignore() {
        let tmp = std::env::temp_dir().join(format!("glcode-watch-extra-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join(".gitignore"), "*.log\nbuild/\n").unwrap();
        fs::write(tmp.join("main.go"), "package main\n").unwrap();

        let cfg = ScanConfig::default();
        let mut watcher =
            WorkspaceWatcher::with_config(tmp.clone(), Duration::from_millis(0), &cfg);
        assert!(watcher.poll_now(&cfg).is_empty());

        // Ignored files/dirs should NOT trigger spurious deltas.
        fs::write(tmp.join("debug.log"), "noisy log\n").unwrap();
        fs::create_dir_all(tmp.join("build")).unwrap();
        fs::write(tmp.join("build/out.txt"), "artifact\n").unwrap();
        assert!(watcher.poll_now(&cfg).is_empty());

        // Empty directory creation & removal ARE detected.
        fs::create_dir_all(tmp.join("empty_a/nested")).unwrap();
        let d_dir = watcher.poll_now(&cfg);
        assert!(d_dir.dirs_changed());
        assert_eq!(d_dir.added_dirs, vec!["empty_a", "empty_a/nested"]);

        fs::remove_dir_all(tmp.join("empty_a")).unwrap();
        let d_dir_rm = watcher.poll_now(&cfg);
        assert_eq!(d_dir_rm.removed_dirs, vec!["empty_a", "empty_a/nested"]);

        // Binary file creation/modification is detected via stat without reading it.
        fs::write(tmp.join("icon.png"), b"\x89PNG\r\n\x1a\n\0\0\0").unwrap();
        let d_bin = watcher.poll_now(&cfg);
        assert_eq!(d_bin.created, vec!["icon.png"]);

        let _ = fs::remove_dir_all(&tmp);
    }
}
