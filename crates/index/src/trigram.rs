//! Trigram full-text inverted index (clean-room equivalent of IntelliJ `TrigramIndex`).
//!
//! Maps every 3-byte sequence of case-folded UTF-8 text to sorted posting lists
//! of `FileId`s. During Find in Files, query trigrams intersect posting lists in
//! ascending cardinality order so the vast majority of files are pruned without
//! ever scanning their text.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Dense identifier for an indexed file.
pub type FileId = u32;

/// Packed 3-byte trigram key: `(b0 << 16) | (b1 << 8) | b2`.
pub type TrigramKey = u32;

/// Options for Find in Files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub path_filter: Option<String>,
    pub max_matches: usize,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            case_sensitive: false,
            whole_word: false,
            path_filter: None,
            max_matches: 500,
        }
    }
}

/// A single line/column hit produced by Find in Files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextMatch {
    pub file_id: FileId,
    pub rel_path: String,
    pub line: u32,
    pub column: u32,
    pub length: usize,
    pub line_text: String,
}

/// Find in Files result including trigram pruning telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindReport {
    pub matches: Vec<TextMatch>,
    pub total_files: usize,
    pub candidate_files: usize,
    pub used_trigrams: bool,
    pub truncated: bool,
}

impl FindReport {
    /// Percentage of workspace files pruned before scanning file content.
    pub fn pruned_percent(&self) -> f64 {
        if self.total_files == 0 {
            return 0.0;
        }
        let pruned = self.total_files.saturating_sub(self.candidate_files);
        (pruned as f64 / self.total_files as f64) * 100.0
    }
}

/// Inverted trigram index over case-folded file bytes.
#[derive(Debug, Default, Clone)]
pub struct TrigramIndex {
    /// Maps trigram -> sorted, deduplicated `Vec<FileId>`.
    postings: HashMap<TrigramKey, Vec<FileId>>,
    /// Per-file list of unique trigrams (enables fast incremental removal/updates).
    file_trigrams: HashMap<FileId, Vec<TrigramKey>>,
}

impl TrigramIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of unique trigrams stored in the index.
    pub fn trigram_count(&self) -> usize {
        self.postings.len()
    }

    /// Indexes or re-indexes `file_id` with `content`.
    pub fn index_file(&mut self, file_id: FileId, content: &str) {
        let trigrams = extract_unique_trigrams(content);
        self.insert_precomputed_trigrams(file_id, trigrams);
    }

    /// Inserts precomputed sorted unique trigrams (computed in parallel via rayon).
    pub(crate) fn insert_precomputed_trigrams(
        &mut self,
        file_id: FileId,
        trigrams: Vec<TrigramKey>,
    ) {
        self.remove_file(file_id);
        for &tri in &trigrams {
            let list = self.postings.entry(tri).or_default();
            if list.last().is_none_or(|&last| last < file_id) {
                list.push(file_id);
            } else if let Err(pos) = list.binary_search(&file_id) {
                list.insert(pos, file_id);
            }
        }
        self.file_trigrams.insert(file_id, trigrams);
    }

    /// Removes `file_id` from all trigram posting lists.
    pub fn remove_file(&mut self, file_id: FileId) {
        if let Some(old_trigrams) = self.file_trigrams.remove(&file_id) {
            for tri in old_trigrams {
                if let Some(list) = self.postings.get_mut(&tri) {
                    if let Ok(pos) = list.binary_search(&file_id) {
                        list.remove(pos);
                    }
                    if list.is_empty() {
                        self.postings.remove(&tri);
                    }
                }
            }
        }
    }

    /// Returns sorted candidate `FileId`s that contain every trigram of `query`.
    /// Returns `None` when `query` is shorter than 3 UTF-8 bytes (caller falls back to full scan).
    pub fn candidate_files(&self, query: &str) -> Option<Vec<FileId>> {
        let query_trigrams = extract_unique_trigrams(query);
        if query_trigrams.is_empty() {
            return None;
        }

        let mut lists: Vec<&[FileId]> = Vec::with_capacity(query_trigrams.len());
        for tri in query_trigrams {
            match self.postings.get(&tri) {
                Some(list) if !list.is_empty() => lists.push(list.as_slice()),
                _ => return Some(Vec::new()),
            }
        }

        // Intersect smallest posting lists first for optimal pruning.
        lists.sort_by_key(|l| l.len());
        let mut acc = lists[0].to_vec();
        for next in &lists[1..] {
            acc = intersect_sorted(&acc, next);
            if acc.is_empty() {
                break;
            }
        }
        Some(acc)
    }

    /// Exposes per-file trigrams for binary persistence.
    pub(crate) fn file_trigrams_iter(&self) -> impl Iterator<Item = (FileId, &[TrigramKey])> {
        self.file_trigrams.iter().map(|(&id, v)| (id, v.as_slice()))
    }

    /// Restores a file's precomputed trigrams directly from persistent cache.
    pub(crate) fn restore_file_trigrams(&mut self, file_id: FileId, trigrams: Vec<TrigramKey>) {
        for &tri in &trigrams {
            let list = self.postings.entry(tri).or_default();
            if list.last().is_none_or(|&last| last < file_id) {
                list.push(file_id);
            } else if let Err(pos) = list.binary_search(&file_id) {
                list.insert(pos, file_id);
            }
        }
        self.file_trigrams.insert(file_id, trigrams);
    }
}

/// Fast open-addressed hash set for deduplicating 24-bit `TrigramKey`s without SipHash overhead.
struct FastTrigramSet {
    slots: Vec<u32>, // u32::MAX denotes empty slot (valid TrigramKey is <= 0x00FF_FFFF)
    len: usize,
}

impl FastTrigramSet {
    fn with_capacity(cap_hint: usize) -> Self {
        let size = (cap_hint * 2).next_power_of_two().max(64);
        Self {
            slots: vec![u32::MAX; size],
            len: 0,
        }
    }

    #[inline]
    fn insert(&mut self, key: u32) {
        if (self.len + 1) * 10 >= self.slots.len() * 7 {
            self.grow();
        }
        let mask = self.slots.len() - 1;
        let mut idx = (key.wrapping_mul(0x9E37_79B9) >> 8) as usize & mask;
        loop {
            let cur = self.slots[idx];
            if cur == key {
                return;
            }
            if cur == u32::MAX {
                self.slots[idx] = key;
                self.len += 1;
                return;
            }
            idx = (idx + 1) & mask;
        }
    }

    fn grow(&mut self) {
        let new_len = self.slots.len() * 2;
        let mask = new_len - 1;
        let mut next = vec![u32::MAX; new_len];
        for &k in &self.slots {
            if k != u32::MAX {
                let mut idx = (k.wrapping_mul(0x9E37_79B9) >> 8) as usize & mask;
                while next[idx] != u32::MAX {
                    idx = (idx + 1) & mask;
                }
                next[idx] = k;
            }
        }
        self.slots = next;
    }

    fn into_sorted_vec(self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.len);
        for k in self.slots {
            if k != u32::MAX {
                out.push(k);
            }
        }
        out.sort_unstable();
        out
    }
}

/// Extracts sorted, deduplicated case-folded 3-byte trigrams from `text`.
pub fn extract_unique_trigrams(text: &str) -> Vec<TrigramKey> {
    if text.len() < 3 {
        return Vec::new();
    }
    if text.is_ascii() {
        let bytes = text.as_bytes();
        if bytes.len() <= 8192 {
            let mut out = Vec::with_capacity(bytes.len() - 2);
            for w in bytes.windows(3) {
                let key = ((w[0].to_ascii_lowercase() as u32) << 16)
                    | ((w[1].to_ascii_lowercase() as u32) << 8)
                    | (w[2].to_ascii_lowercase() as u32);
                out.push(key);
            }
            out.sort_unstable();
            out.dedup();
            return out;
        }
        let mut set = FastTrigramSet::with_capacity((bytes.len() / 4).min(32_768));
        for w in bytes.windows(3) {
            let key = ((w[0].to_ascii_lowercase() as u32) << 16)
                | ((w[1].to_ascii_lowercase() as u32) << 8)
                | (w[2].to_ascii_lowercase() as u32);
            set.insert(key);
        }
        return set.into_sorted_vec();
    }

    let lowered = text.to_lowercase();
    let bytes = lowered.as_bytes();
    if bytes.len() < 3 {
        return Vec::new();
    }
    if bytes.len() <= 8192 {
        let mut out = Vec::with_capacity(bytes.len() - 2);
        for w in bytes.windows(3) {
            let key = ((w[0] as u32) << 16) | ((w[1] as u32) << 8) | (w[2] as u32);
            out.push(key);
        }
        out.sort_unstable();
        out.dedup();
        return out;
    }
    let mut set = FastTrigramSet::with_capacity((bytes.len() / 4).min(32_768));
    for w in bytes.windows(3) {
        let key = ((w[0] as u32) << 16) | ((w[1] as u32) << 8) | (w[2] as u32);
        set.insert(key);
    }
    set.into_sorted_vec()
}

/// Scans `content` for exact matches of `query` according to `options`.
pub fn find_matches_in_text(
    file_id: FileId,
    rel_path: &str,
    content: &str,
    query: &str,
    options: &FindOptions,
    remaining: usize,
    out: &mut Vec<TextMatch>,
) -> bool {
    if query.is_empty() || remaining == 0 {
        return false;
    }

    let needle = if options.case_sensitive {
        query.to_string()
    } else {
        query.to_lowercase()
    };

    let mut found_here = 0usize;
    for (idx, line) in content.lines().enumerate() {
        let haystack_owned;
        let haystack: &str = if options.case_sensitive {
            line
        } else {
            haystack_owned = line.to_lowercase();
            &haystack_owned
        };

        let mut search_start = 0usize;
        while let Some(rel_pos) = haystack[search_start..].find(&needle) {
            let match_start = search_start + rel_pos;
            let match_end = match_start + needle.len();

            if !options.whole_word || is_whole_word(haystack, match_start, match_end) {
                let col_chars = haystack[..match_start].chars().count() as u32 + 1;
                out.push(TextMatch {
                    file_id,
                    rel_path: rel_path.to_string(),
                    line: idx as u32 + 1,
                    column: col_chars,
                    length: query.chars().count(),
                    line_text: line.to_string(),
                });
                found_here += 1;
                if found_here >= remaining {
                    return true;
                }
            }
            search_start = match_start + needle.len().max(1);
            if search_start >= haystack.len() {
                break;
            }
        }
    }
    false
}

fn is_whole_word(line: &str, start: usize, end: usize) -> bool {
    let before_ok = line[..start]
        .chars()
        .next_back()
        .map(|c| !is_ident_char(c))
        .unwrap_or(true);
    let after_ok = line[end..]
        .chars()
        .next()
        .map(|c| !is_ident_char(c))
        .unwrap_or(true);
    before_ok && after_ok
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn intersect_sorted(a: &[FileId], b: &[FileId]) -> Vec<FileId> {
    let mut out = Vec::with_capacity(a.len().min(b.len()));
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigram_prunes_non_matching_files_and_supports_updates() {
        let mut idx = TrigramIndex::new();
        idx.index_file(0, "func NewTokenService() {}");
        idx.index_file(1, "func HealthCheck() {}");
        idx.index_file(2, "type TokenService struct {}");

        let cands = idx.candidate_files("TokenService").unwrap();
        assert_eq!(cands, vec![0, 2]);

        // Case-insensitive query uses the exact same posting lists.
        let cands_ci = idx.candidate_files("tokenservice").unwrap();
        assert_eq!(cands_ci, vec![0, 2]);

        // Updating file 0 removes stale trigrams.
        idx.index_file(0, "func SomethingElse() {}");
        assert_eq!(idx.candidate_files("TokenService").unwrap(), vec![2]);
    }
}
