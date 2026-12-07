//! `glcode-index`: 3-layer incremental indexer (symbols, trigrams, project metadata),
//! persistent binary cache, Find in Files, and Search Everywhere engine for GLCode.

pub mod frameworks;
pub mod hash;
pub mod metadata;
pub mod persistence;
pub mod refactor;
pub mod replace;
pub mod scanner;
pub mod search;
pub mod symbols;
pub mod trigram;
pub mod watcher;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use frameworks::{extract_framework_info, FileFrameworkInfo};
use hash::ContentHash;
use metadata::{
    build_go_run_markers, build_polyglot_run_markers, parse_go_mod, parse_go_work, ProjectMetadata,
    RunLineMarker, RunMarkerKind,
};
use replace::{
    find_advanced, preview_replace, scan_todos, FindInFilesQuery, ReplacePreview, TodoItem,
};
use scanner::{
    read_text_file, scan_workspace_manifest, system_time_to_unix, FileEntryMeta, ManifestResult,
    ScanConfig, ScanWarning,
};
use search::{IndexState, SearchEverywhereEngine, SearchResponse, SearchScope};
use symbols::{extract_file, FileExtraction, GoSubtestDiscovery, Language, SymbolRecord};
use trigram::{
    extract_unique_trigrams, find_matches_in_text, FileId, FindOptions, FindReport, TrigramIndex,
    TrigramKey,
};
use watcher::WatchDelta;

/// Upper bound on in-memory file content cache so huge workspaces stay lean in RAM.
const MAX_CONTENT_CACHE_BYTES: usize = 32 * 1024 * 1024;

/// Metadata stored per indexed file (the VFS/stub manifest entry).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexedFileEntry {
    pub id: FileId,
    pub rel_path: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub mtime_secs: i64,
    #[serde(default)]
    pub mtime_nanos: u32,
    pub content_hash: ContentHash,
    pub language: Language,
    pub package_name: Option<String>,
    pub has_go_main: Option<u32>,
}

/// Summary of an indexing or incremental refresh pass.
#[derive(Debug, Clone, Default)]
pub struct IndexReport {
    pub elapsed: Duration,
    pub total_files: usize,
    pub indexed_files: usize,
    pub reused_unchanged_files: usize,
    pub removed_files: usize,
    pub total_symbols: usize,
    pub total_trigrams: usize,
    pub total_run_markers: usize,
    pub skipped_large_files: usize,
    pub skipped_binary_files: usize,
    pub skipped_unreadable_dirs: usize,
    pub warnings: Vec<ScanWarning>,
}

/// Three-layer workspace index:
/// 1. Structural symbol index (GoLand StubIndex counterpart)
/// 2. Trigram full-text index (IntelliJ TrigramIndex counterpart)
/// 3. Project metadata & gutter RunLineMarker index (Go modules + tests/subtests/main)
#[derive(Debug)]
pub struct WorkspaceIndex {
    root: PathBuf,
    next_file_id: FileId,
    files: Vec<IndexedFileEntry>,
    id_to_slot: HashMap<FileId, usize>,
    path_to_id: HashMap<String, FileId>,
    /// Optional in-memory content cache populated during scanning (lazy-read from disk on cache load).
    contents: HashMap<FileId, String>,
    content_cache_bytes: usize,
    symbols: Vec<SymbolRecord>,
    go_subtests: HashMap<FileId, Vec<GoSubtestDiscovery>>,
    file_frameworks: HashMap<FileId, FileFrameworkInfo>,
    all_dirs: Vec<String>,
    empty_dirs: Vec<String>,
    pub(crate) trigrams: TrigramIndex,
    pub(crate) metadata: ProjectMetadata,
}

impl WorkspaceIndex {
    /// Creates an empty index rooted at `root`.
    pub fn empty(root: PathBuf) -> Self {
        Self {
            root,
            next_file_id: 0,
            files: Vec::new(),
            id_to_slot: HashMap::new(),
            path_to_id: HashMap::new(),
            contents: HashMap::new(),
            content_cache_bytes: 0,
            symbols: Vec::new(),
            go_subtests: HashMap::new(),
            file_frameworks: HashMap::new(),
            all_dirs: Vec::new(),
            empty_dirs: Vec::new(),
            trigrams: TrigramIndex::new(),
            metadata: ProjectMetadata::default(),
        }
    }

    /// Builds a fresh index over `root`.
    pub fn build(root: &Path, config: &ScanConfig) -> io::Result<(Self, IndexReport)> {
        let canonical = fs::canonicalize(root)?;
        let mut index = Self::empty(canonical);
        let report = index.refresh(config)?;
        Ok((index, report))
    }

    /// Loads a persisted binary cache from `cache_path` if present & valid, then
    /// performs an incremental refresh (only re-indexing modified/new files).
    pub fn open_or_build(
        root: &Path,
        cache_path: &Path,
        config: &ScanConfig,
    ) -> io::Result<(Self, IndexReport)> {
        let (index, report, _manifest) =
            Self::open_or_build_with_manifest(root, cache_path, config)?;
        Ok((index, report))
    }

    /// Loads the persisted cache **without** walking the workspace: the instant-startup path.
    /// The result may be stale (files changed while the IDE was closed); callers must follow up
    /// with [`Self::open_or_build_with_manifest`] (e.g. on a background thread) and swap the
    /// verified index in. Fails when there is no valid cache or it holds no files.
    pub fn open_cached(root: &Path, cache_path: &Path) -> io::Result<(Self, IndexReport)> {
        let start = Instant::now();
        let canonical = fs::canonicalize(root)?;
        let index = persistence::load_index(&canonical, cache_path)?;
        if index.files.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "index cache holds no files",
            ));
        }
        let report = IndexReport {
            elapsed: start.elapsed(),
            total_files: index.files.len(),
            reused_unchanged_files: index.files.len(),
            total_symbols: index.symbols.len(),
            total_trigrams: index.trigrams.trigram_count(),
            total_run_markers: index.metadata.run_markers.len(),
            ..IndexReport::default()
        };
        Ok((index, report))
    }

    /// Like [`Self::open_or_build`], also returning the stat [`ManifestResult`] so callers
    /// can initialize a [`watcher::WorkspaceWatcher`] without walking the filesystem a second time.
    pub fn open_or_build_with_manifest(
        root: &Path,
        cache_path: &Path,
        config: &ScanConfig,
    ) -> io::Result<(Self, IndexReport, ManifestResult)> {
        let canonical = fs::canonicalize(root)?;
        let mut index = match persistence::load_index(&canonical, cache_path) {
            Ok(loaded) => loaded,
            Err(_) => Self::empty(canonical),
        };
        let (report, manifest) = index.refresh_with_manifest(config)?;
        Ok((index, report, manifest))
    }

    /// Incrementally updates the 3-layer index from disk.
    /// Stat-unchanged files (older than the 2s racy-clean window) skip reading completely;
    /// new or modified files are read, hashed, parsed, and trigram-indexed in parallel via `rayon`.
    pub fn refresh(&mut self, config: &ScanConfig) -> io::Result<IndexReport> {
        let (report, _manifest) = self.refresh_with_manifest(config)?;
        Ok(report)
    }

    fn refresh_with_manifest(
        &mut self,
        config: &ScanConfig,
    ) -> io::Result<(IndexReport, ManifestResult)> {
        let start = Instant::now();
        let manifest = scan_workspace_manifest(&self.root, config)?;

        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        struct WorkItem {
            meta: FileEntryMeta,
            existing: Option<(FileId, ContentHash)>,
        }

        enum WorkOutcome {
            UnchangedContent {
                fid: FileId,
                size_bytes: u64,
                mtime_secs: i64,
                mtime_nanos: u32,
                content: String,
            },
            Indexed {
                existing_id: Option<FileId>,
                rel_path: String,
                size_bytes: u64,
                mtime_secs: i64,
                mtime_nanos: u32,
                hash: ContentHash,
                ext: Box<FileExtraction>,
                fw: Box<FileFrameworkInfo>,
                trigrams: Vec<TrigramKey>,
                content: String,
            },
            SkippedBinary {
                rel_path: String,
                existing_id: Option<FileId>,
            },
            Unreadable {
                rel_path: String,
                reason: String,
            },
        }

        let mut seen_paths = HashSet::with_capacity(manifest.files.len());
        let mut work_items: Vec<WorkItem> = Vec::new();
        let mut reused_unchanged_files = 0usize;
        let mut go_meta_changed = false;

        for meta in &manifest.files {
            seen_paths.insert(meta.rel_path.clone());
            let file_name = meta.rel_path.rsplit('/').next().unwrap_or(&meta.rel_path);
            let is_go_meta = file_name == "go.mod" || meta.rel_path == "go.work";

            if let Some(&existing_id) = self.path_to_id.get(&meta.rel_path) {
                let slot = self.id_to_slot[&existing_id];
                let existing = &self.files[slot];
                let stat_matches = existing.size_bytes == meta.size_bytes
                    && existing.mtime_secs == meta.mtime_secs
                    && existing.mtime_nanos == meta.mtime_nanos
                    && existing.mtime_secs > 0
                    && now_secs.saturating_sub(meta.mtime_secs) >= 2;
                if stat_matches {
                    // File metadata is provably clean (outside 2s racy window): reuse without reading!
                    reused_unchanged_files += 1;
                    continue;
                }
                if is_go_meta {
                    go_meta_changed = true;
                }
                work_items.push(WorkItem {
                    meta: meta.clone(),
                    existing: Some((existing_id, existing.content_hash)),
                });
            } else {
                if is_go_meta {
                    go_meta_changed = true;
                }
                work_items.push(WorkItem {
                    meta: meta.clone(),
                    existing: None,
                });
            }
        }

        // Parallel I/O + hashing + symbol/framework/trigram extraction across CPU cores!
        let outcomes: Vec<WorkOutcome> = work_items
            .into_par_iter()
            .map(|item| match read_text_file(&item.meta.abs_path) {
                Ok(Some(content)) => {
                    let hash = ContentHash::of_bytes(content.as_bytes());
                    if let Some((fid, old_hash)) = item.existing {
                        if old_hash == hash {
                            return WorkOutcome::UnchangedContent {
                                fid,
                                size_bytes: item.meta.size_bytes,
                                mtime_secs: item.meta.mtime_secs,
                                mtime_nanos: item.meta.mtime_nanos,
                                content,
                            };
                        }
                    }
                    // Temporary fid (0) for new files; patched on merge.
                    let temp_fid = item.existing.map(|(id, _)| id).unwrap_or(0);
                    let (ext, fw) = extract_guarded(temp_fid, &item.meta.rel_path, &content);
                    let trigrams = extract_unique_trigrams(&content);
                    WorkOutcome::Indexed {
                        existing_id: item.existing.map(|(id, _)| id),
                        rel_path: item.meta.rel_path,
                        size_bytes: item.meta.size_bytes,
                        mtime_secs: item.meta.mtime_secs,
                        mtime_nanos: item.meta.mtime_nanos,
                        hash,
                        ext: Box::new(ext),
                        fw: Box::new(fw),
                        trigrams,
                        content,
                    }
                }
                Ok(None) => WorkOutcome::SkippedBinary {
                    rel_path: item.meta.rel_path,
                    existing_id: item.existing.map(|(id, _)| id),
                },
                Err(err) => WorkOutcome::Unreadable {
                    rel_path: item.meta.rel_path,
                    reason: err.to_string(),
                },
            })
            .collect();

        let mut indexed_files = 0usize;
        let mut skipped_binary_files = 0usize;
        let mut warnings = manifest.warnings.clone();
        let mut extra_removed_ids: HashSet<FileId> = HashSet::new();

        // Strip stale symbols for all modified files in a single O(N) pass before merging new ones.
        let mut reindexed_existing_ids: HashSet<FileId> = HashSet::new();
        for outcome in &outcomes {
            if let WorkOutcome::Indexed {
                existing_id: Some(fid),
                ..
            } = outcome
            {
                reindexed_existing_ids.insert(*fid);
            }
        }
        if !reindexed_existing_ids.is_empty() {
            self.symbols
                .retain(|s| !reindexed_existing_ids.contains(&s.file_id));
        }

        for outcome in outcomes {
            match outcome {
                WorkOutcome::UnchangedContent {
                    fid,
                    size_bytes,
                    mtime_secs,
                    mtime_nanos,
                    content,
                } => {
                    let slot = self.id_to_slot[&fid];
                    self.files[slot].size_bytes = size_bytes;
                    self.files[slot].mtime_secs = mtime_secs;
                    self.files[slot].mtime_nanos = mtime_nanos;
                    self.cache_content_if_fits(fid, content);
                    reused_unchanged_files += 1;
                }
                WorkOutcome::Indexed {
                    existing_id,
                    rel_path,
                    size_bytes,
                    mtime_secs,
                    mtime_nanos,
                    hash,
                    mut ext,
                    fw,
                    trigrams,
                    content,
                } => {
                    if let Some(fid) = existing_id {
                        self.go_subtests.remove(&fid);
                        self.file_frameworks.remove(&fid);
                        if !fw.endpoints.is_empty()
                            || !fw.inspections.is_empty()
                            || !fw.ci3_refs.is_empty()
                            || !fw.ci4_hints.is_empty()
                            || !fw.swoole_servers.is_empty()
                            || fw.has_ci4_spark
                        {
                            self.file_frameworks.insert(fid, *fw);
                        }
                        self.trigrams.insert_precomputed_trigrams(fid, trigrams);
                        let slot = self.id_to_slot[&fid];
                        let entry = &mut self.files[slot];
                        entry.size_bytes = size_bytes;
                        entry.mtime_secs = mtime_secs;
                        entry.mtime_nanos = mtime_nanos;
                        entry.content_hash = hash;
                        entry.language = ext.language.unwrap_or(Language::Other);
                        entry.package_name = ext.package_name;
                        entry.has_go_main = ext.has_go_main;
                        // Old symbols for `reindexed_existing_ids` are stripped in one batch below.
                        self.symbols.extend(ext.symbols);
                        if !ext.go_subtests.is_empty() {
                            self.go_subtests.insert(fid, ext.go_subtests);
                        }
                        self.cache_content_if_fits(fid, content);
                        indexed_files += 1;
                    } else {
                        let fid = self.alloc_file_id();
                        for sym in &mut ext.symbols {
                            sym.file_id = fid;
                        }
                        if !fw.endpoints.is_empty()
                            || !fw.inspections.is_empty()
                            || !fw.ci3_refs.is_empty()
                            || !fw.ci4_hints.is_empty()
                            || !fw.swoole_servers.is_empty()
                            || fw.has_ci4_spark
                        {
                            self.file_frameworks.insert(fid, *fw);
                        }
                        self.trigrams.insert_precomputed_trigrams(fid, trigrams);
                        let entry = IndexedFileEntry {
                            id: fid,
                            rel_path: rel_path.clone(),
                            size_bytes,
                            mtime_secs,
                            mtime_nanos,
                            content_hash: hash,
                            language: ext.language.unwrap_or(Language::Other),
                            package_name: ext.package_name,
                            has_go_main: ext.has_go_main,
                        };
                        let slot = self.files.len();
                        self.files.push(entry);
                        self.id_to_slot.insert(fid, slot);
                        self.path_to_id.insert(rel_path, fid);
                        self.symbols.extend(ext.symbols);
                        if !ext.go_subtests.is_empty() {
                            self.go_subtests.insert(fid, ext.go_subtests);
                        }
                        self.cache_content_if_fits(fid, content);
                        indexed_files += 1;
                    }
                }
                WorkOutcome::SkippedBinary {
                    rel_path,
                    existing_id,
                } => {
                    skipped_binary_files += 1;
                    warnings.push(ScanWarning::SkippedBinaryFile {
                        rel_path: rel_path.clone(),
                    });
                    if let Some(fid) = existing_id {
                        self.path_to_id.remove(&rel_path);
                        extra_removed_ids.insert(fid);
                    }
                }
                WorkOutcome::Unreadable { rel_path, reason } => {
                    warnings.push(ScanWarning::UnreadableFile { rel_path, reason });
                }
            }
        }

        // Remove deleted files.
        let removed_paths: Vec<String> = self
            .path_to_id
            .keys()
            .filter(|p| !seen_paths.contains(*p))
            .cloned()
            .collect();
        for p in &removed_paths {
            let file_name = p.rsplit('/').next().unwrap_or(p);
            if file_name == "go.mod" || p == "go.work" {
                go_meta_changed = true;
            }
            if let Some(fid) = self.path_to_id.remove(p) {
                extra_removed_ids.insert(fid);
            }
        }
        let removed_files = extra_removed_ids.len();
        if removed_files > 0 {
            for &fid in &extra_removed_ids {
                self.forget_file_data(fid);
            }
            self.symbols
                .retain(|s| !extra_removed_ids.contains(&s.file_id));
            self.files.retain(|f| !extra_removed_ids.contains(&f.id));
            self.rebuild_slot_map();
        }

        self.all_dirs = manifest.dirs.clone();
        if indexed_files > 0 {
            self.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
            self.rebuild_slot_map();
        }
        self.recompute_empty_dirs();

        // Rebuild go.mod / go.work metadata only when those files changed (or fresh index).
        if go_meta_changed || (self.metadata.go_modules.is_empty() && indexed_files > 0) {
            let mut go_modules = Vec::new();
            let mut go_workspace = None;
            for f in &self.files {
                let file_name = f.rel_path.rsplit('/').next().unwrap_or(&f.rel_path);
                if file_name == "go.mod" {
                    if let Some(txt) = self.read_file_text(f.id) {
                        if let Some(gm) = parse_go_mod(&f.rel_path, &txt) {
                            go_modules.push(gm);
                        }
                    }
                } else if f.rel_path == "go.work" {
                    if let Some(txt) = self.read_file_text(f.id) {
                        go_workspace = Some(parse_go_work(&txt));
                    }
                }
            }
            self.metadata.go_modules = go_modules;
            self.metadata.go_workspace = go_workspace;
        }

        if indexed_files > 0 || removed_files > 0 || self.metadata.run_markers.is_empty() {
            self.rebuild_framework_metadata();
            self.rebuild_run_markers();
        }

        let report = IndexReport {
            elapsed: start.elapsed(),
            total_files: self.files.len(),
            indexed_files,
            reused_unchanged_files,
            removed_files,
            total_symbols: self.symbols.len(),
            total_trigrams: self.trigrams.trigram_count(),
            total_run_markers: self.metadata.run_markers.len(),
            skipped_large_files: manifest.skipped_large_files,
            skipped_binary_files,
            skipped_unreadable_dirs: manifest.skipped_unreadable_dirs,
            warnings,
        };
        Ok((report, manifest))
    }

    /// Applies an incremental `WatchDelta` in sub-millisecond time without re-reading unchanged
    /// workspace files. Falls back to full `refresh` for mass changes or metadata/ignore files.
    pub fn apply_delta(
        &mut self,
        delta: &WatchDelta,
        config: &ScanConfig,
    ) -> io::Result<IndexReport> {
        let needs_full_refresh = delta.is_mass_change
            || delta
                .created
                .iter()
                .chain(delta.modified.iter())
                .chain(delta.deleted.iter())
                .any(|p| {
                    let name = p.rsplit('/').next().unwrap_or(p);
                    matches!(
                        name,
                        ".gitignore"
                            | "compose.yaml"
                            | "compose.yml"
                            | "docker-compose.yml"
                            | "docker-compose.yaml"
                            | "go.mod"
                            | "go.work"
                    )
                });
        if needs_full_refresh {
            return self.refresh(config);
        }

        let start = Instant::now();
        let mut indexed_files = 0usize;
        let mut reused_unchanged_files = 0usize;
        let mut skipped_large_files = 0usize;
        let mut skipped_binary_files = 0usize;
        let mut to_remove: HashSet<String> = delta.deleted.iter().cloned().collect();

        for rel in delta.created.iter().chain(delta.modified.iter()) {
            let abs = self.root.join(rel);
            let Ok(meta) = fs::symlink_metadata(&abs) else {
                to_remove.insert(rel.clone());
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                to_remove.insert(rel.clone());
                continue;
            }
            let size_bytes = meta.len();
            let (mtime_secs, mtime_nanos) = system_time_to_unix(meta.modified().ok());
            if size_bytes > config.max_file_bytes {
                skipped_large_files += 1;
                to_remove.insert(rel.clone());
                continue;
            }
            match read_text_file(&abs) {
                Ok(Some(content)) => {
                    let hash = ContentHash::of_bytes(content.as_bytes());
                    if let Some(&existing_id) = self.path_to_id.get(rel) {
                        let slot = self.id_to_slot[&existing_id];
                        if self.files[slot].content_hash == hash {
                            self.files[slot].mtime_secs = mtime_secs;
                            self.files[slot].mtime_nanos = mtime_nanos;
                            self.cache_content_if_fits(existing_id, content);
                            reused_unchanged_files += 1;
                        } else {
                            self.reindex_single_file(
                                existing_id,
                                rel,
                                size_bytes,
                                mtime_secs,
                                mtime_nanos,
                                hash,
                                content,
                            );
                            indexed_files += 1;
                        }
                    } else {
                        let fid = self.alloc_file_id();
                        self.index_new_file(
                            fid,
                            rel.clone(),
                            size_bytes,
                            mtime_secs,
                            mtime_nanos,
                            hash,
                            content,
                        );
                        indexed_files += 1;
                    }
                }
                Ok(None) => {
                    skipped_binary_files += 1;
                    to_remove.insert(rel.clone());
                }
                Err(_) => {}
            }
        }

        let mut removed_ids = HashSet::new();
        for p in &to_remove {
            if let Some(fid) = self.path_to_id.remove(p) {
                removed_ids.insert(fid);
                self.forget_file_data(fid);
            }
        }
        let removed_files = removed_ids.len();
        if removed_files > 0 {
            self.symbols.retain(|s| !removed_ids.contains(&s.file_id));
            self.files.retain(|f| !removed_ids.contains(&f.id));
        }

        if delta.dirs_changed() {
            let mut dirs: BTreeSet<String> = self.all_dirs.iter().cloned().collect();
            for d in &delta.removed_dirs {
                dirs.remove(d);
            }
            for d in &delta.added_dirs {
                dirs.insert(d.clone());
            }
            self.all_dirs = dirs.into_iter().collect();
        }

        if indexed_files > 0 || removed_files > 0 {
            self.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
            self.rebuild_slot_map();
            self.rebuild_framework_metadata();
            self.rebuild_run_markers();
        }
        if indexed_files > 0 || removed_files > 0 || delta.dirs_changed() {
            self.recompute_empty_dirs();
        }

        Ok(IndexReport {
            elapsed: start.elapsed(),
            total_files: self.files.len(),
            indexed_files,
            reused_unchanged_files,
            removed_files,
            total_symbols: self.symbols.len(),
            total_trigrams: self.trigrams.trigram_count(),
            total_run_markers: self.metadata.run_markers.len(),
            skipped_large_files,
            skipped_binary_files,
            skipped_unreadable_dirs: 0,
            warnings: Vec::new(),
        })
    }

    /// Persists the current index snapshot to `cache_path`.
    pub fn save_cache(&self, cache_path: &Path) -> io::Result<()> {
        persistence::save_index(self, cache_path)
    }

    /// Trigram-accelerated Find in Files.
    pub fn find_in_files(&self, query: &str, options: &FindOptions) -> FindReport {
        let total_files = self.files.len();
        if query.is_empty() {
            return FindReport {
                matches: Vec::new(),
                total_files,
                candidate_files: 0,
                used_trigrams: false,
                truncated: false,
            };
        }

        let (candidates, used_trigrams): (Vec<FileId>, bool) =
            match self.trigrams.candidate_files(query) {
                Some(cands) => (cands, true),
                None => (self.files.iter().map(|f| f.id).collect(), false),
            };

        let mut matches = Vec::new();
        let mut truncated = false;
        let mut scanned_candidates = 0usize;

        for fid in candidates {
            let slot = match self.id_to_slot.get(&fid) {
                Some(&s) => s,
                None => continue,
            };
            let entry = &self.files[slot];
            if let Some(ref pf) = options.path_filter {
                if !entry.rel_path.contains(pf.as_str()) {
                    continue;
                }
            }
            scanned_candidates += 1;

            let remaining = options.max_matches.saturating_sub(matches.len());
            if remaining == 0 {
                truncated = true;
                break;
            }

            if let Some(text) = self.contents.get(&fid) {
                if find_matches_in_text(
                    fid,
                    &entry.rel_path,
                    text,
                    query,
                    options,
                    remaining,
                    &mut matches,
                ) {
                    truncated = true;
                    break;
                }
            } else {
                // Lazy read from disk if index was loaded from binary cache without reading files.
                let abs_path = self.root.join(&entry.rel_path);
                if let Ok(text) = fs::read_to_string(&abs_path) {
                    if find_matches_in_text(
                        fid,
                        &entry.rel_path,
                        &text,
                        query,
                        options,
                        remaining,
                        &mut matches,
                    ) {
                        truncated = true;
                        break;
                    }
                }
            }
        }

        FindReport {
            matches,
            total_files,
            candidate_files: scanned_candidates,
            used_trigrams,
            truncated,
        }
    }

    /// Runs a Search Everywhere query using the default providers.
    pub fn search_everywhere(
        &self,
        query: &str,
        scope: SearchScope,
        state: IndexState,
        limit: usize,
    ) -> SearchResponse {
        let engine = SearchEverywhereEngine::new();
        engine.query(self, query, scope, state, limit)
    }

    /// Advanced Find in Files supporting regex and glob include/exclude masks.
    pub fn find_advanced(&self, query: &FindInFilesQuery) -> Result<FindReport, String> {
        find_advanced(self, query)
    }

    /// Computes a non-destructive Replace in Files preview.
    pub fn preview_replace(
        &self,
        query: &FindInFilesQuery,
        replacement: &str,
    ) -> Result<ReplacePreview, String> {
        preview_replace(self, query, replacement)
    }

    /// Scans all indexed workspace files for TODO / FIXME / HACK comments.
    pub fn todos(&self) -> Vec<TodoItem> {
        scan_todos(self)
    }

    /// Returns a borrowed slice of `file_id`'s cached text if already in RAM (zero allocation).
    pub(crate) fn file_content_ref(&self, file_id: FileId) -> Option<&str> {
        self.contents.get(&file_id).map(String::as_str)
    }

    /// Returns cached or lazily-loaded UTF-8 text of `file_id`.
    pub fn read_file_text(&self, file_id: FileId) -> Option<String> {
        if let Some(s) = self.contents.get(&file_id) {
            return Some(s.clone());
        }
        let rel = self.file_path(file_id)?;
        fs::read_to_string(self.root.join(rel)).ok()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn files(&self) -> &[IndexedFileEntry] {
        &self.files
    }

    pub fn all_dirs(&self) -> &[String] {
        &self.all_dirs
    }

    pub fn empty_dirs(&self) -> &[String] {
        &self.empty_dirs
    }

    fn recompute_empty_dirs(&mut self) {
        let mut non_leaf: HashSet<&str> = HashSet::new();
        for f in &self.files {
            let mut cur = f.rel_path.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if !non_leaf.insert(parent) {
                    break;
                }
                cur = parent;
            }
        }
        for d in &self.all_dirs {
            let mut cur = d.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if !non_leaf.insert(parent) {
                    break;
                }
                cur = parent;
            }
        }
        self.empty_dirs = self
            .all_dirs
            .iter()
            .filter(|d| !non_leaf.contains(d.as_str()))
            .cloned()
            .collect();
    }

    pub fn symbols(&self) -> &[SymbolRecord] {
        &self.symbols
    }

    pub fn metadata(&self) -> &ProjectMetadata {
        &self.metadata
    }

    pub fn run_markers(&self) -> &[RunLineMarker] {
        &self.metadata.run_markers
    }

    pub fn file_path(&self, file_id: FileId) -> Option<&str> {
        self.id_to_slot
            .get(&file_id)
            .and_then(|&slot| self.files.get(slot))
            .map(|f| f.rel_path.as_str())
    }

    pub(crate) fn all_go_subtests(&self) -> Vec<(FileId, &GoSubtestDiscovery)> {
        let mut out = Vec::new();
        for (&fid, list) in &self.go_subtests {
            for sub in list {
                out.push((fid, sub));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.line.cmp(&b.1.line)));
        out
    }

    pub(crate) fn insert_restored_file(&mut self, entry: IndexedFileEntry) {
        if entry.id >= self.next_file_id {
            self.next_file_id = entry.id + 1;
        }
        let slot = self.files.len();
        self.id_to_slot.insert(entry.id, slot);
        self.path_to_id.insert(entry.rel_path.clone(), entry.id);
        self.files.push(entry);
    }

    /// Keeps the restored data for display but makes the next refresh re-read and re-extract
    /// every file: a cache written by another analyzer version may hold wrong symbols.
    pub(crate) fn invalidate_analysis(&mut self) {
        for f in &mut self.files {
            f.mtime_secs = 0;
            f.mtime_nanos = 0;
            f.content_hash = ContentHash(0);
        }
    }

    pub(crate) fn insert_restored_symbol(&mut self, sym: SymbolRecord) {
        self.symbols.push(sym);
    }

    pub(crate) fn insert_restored_subtest(&mut self, file_id: FileId, sub: GoSubtestDiscovery) {
        self.go_subtests.entry(file_id).or_default().push(sub);
    }

    pub(crate) fn insert_restored_framework(&mut self, file_id: FileId, info: FileFrameworkInfo) {
        self.file_frameworks.insert(file_id, info);
    }

    pub(crate) fn file_frameworks_iter(
        &self,
    ) -> impl Iterator<Item = (FileId, &FileFrameworkInfo)> {
        self.file_frameworks.iter().map(|(&id, info)| (id, info))
    }

    /// Drops a removed file's trigrams, cached content, subtests and framework data.
    /// The content cache's byte counter must shrink with it: `apply_delta` used to remove
    /// content without doing so, the counter only grew, and after enough edits and deletes the
    /// cache stopped accepting any file (every search then re-read files from disk).
    fn forget_file_data(&mut self, fid: FileId) {
        self.trigrams.remove_file(fid);
        if let Some(old) = self.contents.remove(&fid) {
            self.content_cache_bytes = self.content_cache_bytes.saturating_sub(old.len());
        }
        self.go_subtests.remove(&fid);
        self.file_frameworks.remove(&fid);
    }

    #[cfg(test)]
    fn content_cache_consistent(&self) -> bool {
        self.content_cache_bytes == self.contents.values().map(String::len).sum::<usize>()
    }

    fn cache_content_if_fits(&mut self, fid: FileId, content: String) {
        if let Some(old) = self.contents.remove(&fid) {
            self.content_cache_bytes = self.content_cache_bytes.saturating_sub(old.len());
        }
        if self.content_cache_bytes + content.len() <= MAX_CONTENT_CACHE_BYTES {
            self.content_cache_bytes += content.len();
            self.contents.insert(fid, content);
        }
    }

    pub(crate) fn rebuild_framework_metadata(&mut self) {
        self.metadata.endpoints.clear();
        self.metadata.framework_inspections.clear();
        self.metadata.ci3_refs.clear();
        self.metadata.ci4_hints.clear();
        self.metadata.swoole_servers.clear();

        let mut fids: Vec<FileId> = self.file_frameworks.keys().copied().collect();
        fids.sort_unstable();
        for fid in fids {
            if let Some(info) = self.file_frameworks.get(&fid) {
                self.metadata
                    .endpoints
                    .extend(info.endpoints.iter().cloned());
                self.metadata
                    .framework_inspections
                    .extend(info.inspections.iter().cloned());
                self.metadata.ci3_refs.extend(info.ci3_refs.iter().cloned());
                self.metadata
                    .ci4_hints
                    .extend(info.ci4_hints.iter().cloned());
                self.metadata
                    .swoole_servers
                    .extend(info.swoole_servers.iter().cloned());
            }
        }
    }

    pub(crate) fn rebuild_run_markers(&mut self) {
        let mut by_file_syms: HashMap<FileId, Vec<SymbolRecord>> = HashMap::new();
        for s in &self.symbols {
            by_file_syms.entry(s.file_id).or_default().push(s.clone());
        }

        let mut markers = Vec::new();
        for f in &self.files {
            let file_syms = by_file_syms.remove(&f.id).unwrap_or_default();
            if f.language == Language::Go {
                let ext = FileExtraction {
                    language: Some(Language::Go),
                    package_name: f.package_name.clone(),
                    symbols: file_syms,
                    go_subtests: self.go_subtests.get(&f.id).cloned().unwrap_or_default(),
                    has_go_main: f.has_go_main,
                };
                markers.extend(build_go_run_markers(f.id, &f.rel_path, &ext));
            } else {
                markers.extend(build_polyglot_run_markers(
                    f.id,
                    &f.rel_path,
                    f.language,
                    &file_syms,
                ));
            }

            if let Some(fw) = self.file_frameworks.get(&f.id) {
                if fw.has_ci4_spark {
                    markers.push(RunLineMarker {
                        id: format!("ci4:spark:{}", f.rel_path),
                        file_id: f.id,
                        rel_path: f.rel_path.clone(),
                        package_dir: ".".into(),
                        line: 1,
                        kind: RunMarkerKind::SparkServe,
                        display_name: "Run CodeIgniter 4 (php spark serve)".into(),
                        test_filter: None,
                        command: vec!["php".into(), "spark".into(), "serve".into()],
                    });
                }
                for srv in &fw.swoole_servers {
                    markers.push(RunLineMarker {
                        id: format!("swoole:{}:{}:{}", srv.protocol, srv.rel_path, srv.line),
                        file_id: f.id,
                        rel_path: srv.rel_path.clone(),
                        package_dir: ".".into(),
                        line: srv.line,
                        kind: RunMarkerKind::SwooleServer,
                        display_name: format!(
                            "Run Swoole {} server ({})",
                            srv.protocol, srv.rel_path
                        ),
                        test_filter: None,
                        command: vec!["php".into(), srv.rel_path.clone()],
                    });
                }
            }
        }

        markers.sort_by(|a, b| {
            a.rel_path
                .cmp(&b.rel_path)
                .then_with(|| a.line.cmp(&b.line))
        });
        self.metadata.run_markers = markers;
    }

    fn alloc_file_id(&mut self) -> FileId {
        let id = self.next_file_id;
        self.next_file_id += 1;
        id
    }

    #[allow(clippy::too_many_arguments)]
    fn index_new_file(
        &mut self,
        fid: FileId,
        rel_path: String,
        size_bytes: u64,
        mtime_secs: i64,
        mtime_nanos: u32,
        content_hash: ContentHash,
        content: String,
    ) {
        let (ext, fw) = extract_guarded(fid, &rel_path, &content);
        if !fw.endpoints.is_empty()
            || !fw.inspections.is_empty()
            || !fw.ci3_refs.is_empty()
            || !fw.ci4_hints.is_empty()
            || !fw.swoole_servers.is_empty()
            || fw.has_ci4_spark
        {
            self.file_frameworks.insert(fid, fw);
        }
        self.trigrams.index_file(fid, &content);

        let entry = IndexedFileEntry {
            id: fid,
            rel_path: rel_path.clone(),
            size_bytes,
            mtime_secs,
            mtime_nanos,
            content_hash,
            language: ext.language.unwrap_or(Language::Other),
            package_name: ext.package_name,
            has_go_main: ext.has_go_main,
        };
        let slot = self.files.len();
        self.files.push(entry);
        self.id_to_slot.insert(fid, slot);
        self.path_to_id.insert(rel_path, fid);
        self.symbols.extend(ext.symbols);
        if !ext.go_subtests.is_empty() {
            self.go_subtests.insert(fid, ext.go_subtests);
        }
        self.cache_content_if_fits(fid, content);
    }

    #[allow(clippy::too_many_arguments)]
    fn reindex_single_file(
        &mut self,
        fid: FileId,
        rel_path: &str,
        size_bytes: u64,
        mtime_secs: i64,
        mtime_nanos: u32,
        content_hash: ContentHash,
        content: String,
    ) {
        self.symbols.retain(|s| s.file_id != fid);
        self.go_subtests.remove(&fid);
        self.file_frameworks.remove(&fid);

        let (ext, fw) = extract_guarded(fid, rel_path, &content);
        if !fw.endpoints.is_empty()
            || !fw.inspections.is_empty()
            || !fw.ci3_refs.is_empty()
            || !fw.ci4_hints.is_empty()
            || !fw.swoole_servers.is_empty()
            || fw.has_ci4_spark
        {
            self.file_frameworks.insert(fid, fw);
        }
        self.trigrams.index_file(fid, &content);

        let slot = self.id_to_slot[&fid];
        let entry = &mut self.files[slot];
        entry.size_bytes = size_bytes;
        entry.mtime_secs = mtime_secs;
        entry.mtime_nanos = mtime_nanos;
        entry.content_hash = content_hash;
        entry.language = ext.language.unwrap_or(Language::Other);
        entry.package_name = ext.package_name;
        entry.has_go_main = ext.has_go_main;

        self.symbols.extend(ext.symbols);
        if !ext.go_subtests.is_empty() {
            self.go_subtests.insert(fid, ext.go_subtests);
        }
        self.cache_content_if_fits(fid, content);
    }

    fn rebuild_slot_map(&mut self) {
        self.id_to_slot.clear();
        for (slot, entry) in self.files.iter().enumerate() {
            self.id_to_slot.insert(entry.id, slot);
        }
    }
}

/// Runs the lexical extractors for one file, isolating panics.
///
/// The extractors are hand-written heuristics over arbitrary user files; a bug in one of them
/// must not abort indexing of the whole project (and with it the IDE, since indexing runs on
/// rayon workers without unwinding boundaries). A file whose extraction panics is still kept
/// in the file list and the trigram index, just without symbols.
fn extract_guarded(
    fid: FileId,
    rel_path: &str,
    content: &str,
) -> (FileExtraction, FileFrameworkInfo) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        (
            extract_file(fid, rel_path, content),
            extract_framework_info(rel_path, content),
        )
    }))
    .unwrap_or_else(|_| {
        eprintln!("glcode-index: symbol extraction failed for {rel_path}; indexed as plain text");
        (FileExtraction::default(), FileFrameworkInfo::default())
    })
}

#[cfg(test)]
mod content_cache_tests {
    use super::*;
    use crate::watcher::WatchDelta;

    #[test]
    fn deleting_files_through_deltas_frees_content_cache_bytes() {
        let dir = std::env::temp_dir().join(format!("glcode-ccache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            fs::write(
                dir.join(format!("f{i}.go")),
                format!("package main\nfunc F{i}() {{}}\n"),
            )
            .unwrap();
        }
        let cfg = ScanConfig::default();
        let (mut idx, _) = WorkspaceIndex::build(&dir, &cfg).unwrap();
        assert!(idx.content_cache_consistent());
        for i in 0..5 {
            let rel = format!("f{i}.go");
            fs::remove_file(dir.join(&rel)).unwrap();
            let delta = WatchDelta {
                deleted: vec![rel],
                ..WatchDelta::default()
            };
            idx.apply_delta(&delta, &cfg).unwrap();
            assert!(idx.content_cache_consistent(), "after deleting f{i}.go");
        }
        assert_eq!(idx.content_cache_bytes, 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
