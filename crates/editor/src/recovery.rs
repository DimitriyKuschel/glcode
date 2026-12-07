//! Crash recovery write-ahead log (WAL) journal and 30-day git-independent
//! local file history store.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cursor::CursorSet;
use crate::rope::RopeBuffer;
use crate::transaction::{apply_edits, Transaction, UndoTree};

/// Default retention window for `LocalHistoryStore` (30 days).
pub const DEFAULT_RETENTION_DAYS: i64 = 30;

/// Computes a lowercase SHA-256 hex digest of UTF-8 text.
pub fn content_hash(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hex::encode(hasher.finalize())
}

/// Computes a stable SHA-256 hex key for a document path.
pub fn path_hash(path: &Path) -> String {
    let normalized = path.to_string_lossy();
    content_hash(normalized.as_ref())
}

/// One checksummed JSONL record written to `.glcode/recovery/<hash>.wal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalEntry {
    pub doc_path: String,
    pub base_content_hash: Option<String>,
    pub transaction: Transaction,
    pub checksum: String,
}

impl WalEntry {
    fn compute_checksum(doc_path: &str, tx: &Transaction) -> String {
        let payload = serde_json::to_string(tx).unwrap_or_default();
        let mut hasher = Sha256::new();
        hasher.update(doc_path.as_bytes());
        hasher.update(b":");
        hasher.update(payload.as_bytes());
        hex::encode(hasher.finalize())
    }

    fn verify(&self) -> bool {
        Self::compute_checksum(&self.doc_path, &self.transaction) == self.checksum
    }
}

/// Output of replaying a crash-recovery WAL onto a disk file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveredDocument {
    pub buffer: RopeBuffer,
    pub cursors: CursorSet,
    pub undo_tree: UndoTree,
    pub replayed_transactions: usize,
    pub skipped_corrupt_entries: usize,
}

/// Write-ahead log journal storing unsaved editor transactions under `.glcode/recovery/<hash>.wal`.
#[derive(Debug, Clone)]
pub struct RecoveryJournal {
    recovery_dir: PathBuf,
}

impl RecoveryJournal {
    /// Creates a recovery journal storing WAL files under `<workspace_root>/.glcode/recovery`.
    pub fn new(workspace_root: impl AsRef<Path>) -> Self {
        Self {
            recovery_dir: workspace_root.as_ref().join(".glcode").join("recovery"),
        }
    }

    /// Returns the recovery directory path.
    pub fn recovery_dir(&self) -> &Path {
        &self.recovery_dir
    }

    /// Deterministic WAL file path `.glcode/recovery/<sha256>.wal` for `doc_path`.
    pub fn wal_path_for(&self, doc_path: &Path) -> PathBuf {
        self.recovery_dir
            .join(format!("{}.wal", path_hash(doc_path)))
    }

    /// Appends `tx` as a checksummed WAL record and syncs it to disk.
    pub fn append(&self, doc_path: &Path, tx: &Transaction) -> io::Result<PathBuf> {
        self.append_with_base_hash(doc_path, None, tx)
    }

    /// Appends `tx` along with the optional SHA-256 hash of the base on-disk content.
    pub fn append_with_base_hash(
        &self,
        doc_path: &Path,
        base_content_hash: Option<&str>,
        tx: &Transaction,
    ) -> io::Result<PathBuf> {
        fs::create_dir_all(&self.recovery_dir)?;
        let wal_path = self.wal_path_for(doc_path);
        let doc_str = doc_path.to_string_lossy().to_string();
        let checksum = WalEntry::compute_checksum(&doc_str, tx);
        let entry = WalEntry {
            doc_path: doc_str,
            base_content_hash: base_content_hash.map(ToOwned::to_owned),
            transaction: tx.clone(),
            checksum,
        };
        let mut line = serde_json::to_string(&entry)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        line.push('\n');

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&wal_path)?;
        file.write_all(line.as_bytes())?;
        file.sync_data()?;
        Ok(wal_path)
    }

    /// Replays all valid checksummed transactions from `doc_path`'s WAL.
    ///
    /// Any truncated or checksum-mismatched line (e.g. from a mid-write crash) is skipped.
    pub fn replay(&self, doc_path: &Path) -> io::Result<Vec<Transaction>> {
        let (txs, _) = self.replay_with_stats(doc_path)?;
        Ok(txs)
    }

    fn replay_with_stats(&self, doc_path: &Path) -> io::Result<(Vec<Transaction>, usize)> {
        let wal_path = self.wal_path_for(doc_path);
        if !wal_path.exists() {
            return Ok((Vec::new(), 0));
        }
        let file = File::open(&wal_path)?;
        let reader = BufReader::new(file);
        let mut txs = Vec::new();
        let mut skipped = 0usize;

        for line_res in reader.lines() {
            let line = match line_res {
                Ok(l) => l,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<WalEntry>(&line) {
                Ok(entry) if entry.verify() => txs.push(entry.transaction),
                _ => skipped += 1,
            }
        }

        Ok((txs, skipped))
    }

    /// Replays WAL transactions on top of `disk_content` to reconstruct unsaved edits on startup.
    pub fn recover_document(
        &self,
        doc_path: &Path,
        disk_content: &str,
    ) -> io::Result<Option<RecoveredDocument>> {
        let (txs, skipped_corrupt_entries) = self.replay_with_stats(doc_path)?;
        if txs.is_empty() {
            return Ok(None);
        }

        let mut buffer = RopeBuffer::from_str(disk_content);
        let mut undo_tree = UndoTree::new();
        let mut cursors = CursorSet::new(0);
        let mut replayed = 0usize;

        for tx in txs {
            undo_tree.break_coalescing();
            let before = tx.before_cursors.clone();
            let after = tx.after_cursors.clone();
            if undo_tree
                .apply(
                    &mut buffer,
                    tx.label.clone(),
                    tx.edits.clone(),
                    before,
                    after.clone(),
                    tx.timestamp_ms,
                )
                .is_ok()
            {
                cursors = after;
                replayed += 1;
            } else {
                // If a transaction can no longer apply cleanly (e.g. disk file changed externally),
                // stop replaying further dependent transactions cleanly.
                break;
            }
        }

        if replayed == 0 {
            return Ok(None);
        }

        Ok(Some(RecoveredDocument {
            buffer,
            cursors,
            undo_tree,
            replayed_transactions: replayed,
            skipped_corrupt_entries,
        }))
    }

    /// Replays raw transactions directly onto an existing `RopeBuffer`.
    pub fn replay_into_buffer(
        &self,
        doc_path: &Path,
        buffer: &mut RopeBuffer,
    ) -> io::Result<usize> {
        let txs = self.replay(doc_path)?;
        let mut count = 0usize;
        for tx in &txs {
            if apply_edits(buffer, &tx.edits).is_ok() {
                count += 1;
            } else {
                break;
            }
        }
        Ok(count)
    }

    /// Removes the WAL file for `doc_path` (typically after a clean save to disk).
    pub fn clear(&self, doc_path: &Path) -> io::Result<()> {
        let wal_path = self.wal_path_for(doc_path);
        if wal_path.exists() {
            fs::remove_file(wal_path)?;
        }
        Ok(())
    }

    /// Lists all existing `.wal` files in the recovery directory.
    pub fn list_wal_files(&self) -> io::Result<Vec<PathBuf>> {
        if !self.recovery_dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.recovery_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("wal") {
                out.push(path);
            }
        }
        out.sort();
        Ok(out)
    }
}

/// Metadata for a single local-history file snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRevision {
    pub id: String,
    pub doc_path: String,
    pub label: String,
    pub timestamp_secs: i64,
    pub content_hash: String,
    pub byte_len: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HistoryIndex {
    revisions: Vec<HistoryRevision>,
    next_seq: u64,
}

/// Line diff classification for comparing local history revisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

/// Single line inside a unified line diff between two revisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
}

/// Git-independent 30-day local file snapshot store under `.glcode/local-history/`.
#[derive(Debug, Clone)]
pub struct LocalHistoryStore {
    history_dir: PathBuf,
    retention_days: i64,
}

impl LocalHistoryStore {
    pub fn new(workspace_root: impl AsRef<Path>) -> Self {
        Self::with_retention_days(workspace_root, DEFAULT_RETENTION_DAYS)
    }

    pub fn with_retention_days(workspace_root: impl AsRef<Path>, retention_days: i64) -> Self {
        Self {
            history_dir: workspace_root
                .as_ref()
                .join(".glcode")
                .join("local-history"),
            retention_days: retention_days.max(1),
        }
    }

    pub fn retention_days(&self) -> i64 {
        self.retention_days
    }

    fn doc_dir(&self, doc_path: &Path) -> PathBuf {
        self.history_dir.join(path_hash(doc_path))
    }

    fn index_path(doc_dir: &Path) -> PathBuf {
        doc_dir.join("index.json")
    }

    fn snapshot_path(doc_dir: &Path, rev_id: &str) -> PathBuf {
        doc_dir.join(format!("{rev_id}.snap"))
    }

    fn load_index(doc_dir: &Path) -> io::Result<HistoryIndex> {
        let path = Self::index_path(doc_dir);
        if !path.exists() {
            return Ok(HistoryIndex::default());
        }
        let raw = fs::read_to_string(path)?;
        serde_json::from_str(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    fn save_index(doc_dir: &Path, index: &HistoryIndex) -> io::Result<()> {
        fs::create_dir_all(doc_dir)?;
        let raw = serde_json::to_string_pretty(index)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        fs::write(Self::index_path(doc_dir), raw)
    }

    /// Saves a snapshot of `content` for `doc_path` using the current UTC timestamp.
    pub fn snapshot(
        &self,
        doc_path: &Path,
        content: &str,
        label: impl Into<String>,
    ) -> io::Result<HistoryRevision> {
        self.snapshot_at(doc_path, content, label, Utc::now().timestamp())
    }

    /// Saves a snapshot of `content` for `doc_path` at an explicit UNIX timestamp (seconds).
    pub fn snapshot_at(
        &self,
        doc_path: &Path,
        content: &str,
        label: impl Into<String>,
        timestamp_secs: i64,
    ) -> io::Result<HistoryRevision> {
        let dir = self.doc_dir(doc_path);
        fs::create_dir_all(&dir)?;
        let mut index = Self::load_index(&dir)?;

        index.next_seq += 1;
        let hash = content_hash(content);
        let short_hash = &hash[..12];
        let id = format!("{timestamp_secs}-{}-{short_hash}", index.next_seq);

        fs::write(Self::snapshot_path(&dir, &id), content.as_bytes())?;

        let rev = HistoryRevision {
            id,
            doc_path: doc_path.to_string_lossy().to_string(),
            label: label.into(),
            timestamp_secs,
            content_hash: hash,
            byte_len: content.len(),
        };
        index.revisions.push(rev.clone());
        Self::save_index(&dir, &index)?;
        Ok(rev)
    }

    /// Lists all recorded revisions for `doc_path`, newest first.
    pub fn list_revisions(&self, doc_path: &Path) -> io::Result<Vec<HistoryRevision>> {
        let dir = self.doc_dir(doc_path);
        let mut revs = Self::load_index(&dir)?.revisions;
        revs.reverse();
        Ok(revs)
    }

    /// Loads and returns the exact file content saved under `revision_id`.
    pub fn restore(&self, doc_path: &Path, revision_id: &str) -> io::Result<String> {
        let dir = self.doc_dir(doc_path);
        let snap_path = Self::snapshot_path(&dir, revision_id);
        fs::read_to_string(snap_path)
    }

    /// Computes a line-by-line diff between two stored revisions (`from_rev_id` -> `to_rev_id`).
    pub fn diff(
        &self,
        doc_path: &Path,
        from_rev_id: &str,
        to_rev_id: &str,
    ) -> io::Result<Vec<DiffLine>> {
        let old_text = self.restore(doc_path, from_rev_id)?;
        let new_text = self.restore(doc_path, to_rev_id)?;
        Ok(diff_lines(&old_text, &new_text))
    }

    /// Computes a line-by-line diff from a stored revision to `current_content`.
    pub fn diff_against_content(
        &self,
        doc_path: &Path,
        revision_id: &str,
        current_content: &str,
    ) -> io::Result<Vec<DiffLine>> {
        let old_text = self.restore(doc_path, revision_id)?;
        Ok(diff_lines(&old_text, current_content))
    }

    /// Prunes all revisions older than `retention_days` relative to `now_secs`.
    ///
    /// Returns the total number of removed revisions across all tracked files.
    pub fn prune_expired(&self, now_secs: i64) -> io::Result<usize> {
        if !self.history_dir.exists() {
            return Ok(0);
        }
        let cutoff = now_secs - self.retention_days * 86_400;
        let mut pruned_total = 0usize;

        for entry in fs::read_dir(&self.history_dir)? {
            let entry = entry?;
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let mut index = Self::load_index(&dir)?;
            let before = index.revisions.len();
            let mut kept = Vec::with_capacity(before);
            for rev in index.revisions.drain(..) {
                if rev.timestamp_secs < cutoff {
                    let snap = Self::snapshot_path(&dir, &rev.id);
                    if snap.exists() {
                        let _ = fs::remove_file(snap);
                    }
                    pruned_total += 1;
                } else {
                    kept.push(rev);
                }
            }
            if kept.len() != before {
                index.revisions = kept;
                Self::save_index(&dir, &index)?;
            }
        }

        Ok(pruned_total)
    }
}

/// Computes an exact LCS line diff between `old_text` and `new_text`.
pub fn diff_lines(old_text: &str, new_text: &str) -> Vec<DiffLine> {
    let old_lines: Vec<&str> = old_text.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    let m = old_lines.len();
    let n = new_lines.len();

    // Guard memory on huge inputs with a simple linear fallback.
    if m.saturating_mul(n) > 4_000_000 {
        let mut out = Vec::with_capacity(m + n);
        for (i, l) in old_lines.iter().enumerate() {
            out.push(DiffLine {
                kind: DiffLineKind::Removed,
                old_line: Some(i),
                new_line: None,
                text: (*l).to_string(),
            });
        }
        for (j, l) in new_lines.iter().enumerate() {
            out.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(j),
                text: (*l).to_string(),
            });
        }
        return out;
    }

    // Standard bottom-up LCS table.
    let mut dp = vec![vec![0u32; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            if old_lines[i] == new_lines[j] {
                dp[i][j] = dp[i + 1][j + 1] + 1;
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut out = Vec::with_capacity(m.max(n));
    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if old_lines[i] == new_lines[j] {
            out.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(i),
                new_line: Some(j),
                text: old_lines[i].to_string(),
            });
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(DiffLine {
                kind: DiffLineKind::Removed,
                old_line: Some(i),
                new_line: None,
                text: old_lines[i].to_string(),
            });
            i += 1;
        } else {
            out.push(DiffLine {
                kind: DiffLineKind::Added,
                old_line: None,
                new_line: Some(j),
                text: new_lines[j].to_string(),
            });
            j += 1;
        }
    }
    while i < m {
        out.push(DiffLine {
            kind: DiffLineKind::Removed,
            old_line: Some(i),
            new_line: None,
            text: old_lines[i].to_string(),
        });
        i += 1;
    }
    while j < n {
        out.push(DiffLine {
            kind: DiffLineKind::Added,
            old_line: None,
            new_line: Some(j),
            text: new_lines[j].to_string(),
        });
        j += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transaction::TextEdit;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_workspace(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("glcode-editor-test-{name}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn wal_appends_replays_and_survives_truncated_tail_record() {
        let ws = temp_workspace("wal");
        let journal = RecoveryJournal::new(&ws);
        let doc_path = Path::new("src/main.rs");

        let disk_content = "fn main() {\n}\n";
        let mut live_buf = RopeBuffer::from_str(disk_content);
        let mut tree = UndoTree::new();

        let tx1 = tree
            .apply(
                &mut live_buf,
                "insert print",
                vec![TextEdit::insert(12, "    println!(\"hi\");\n")],
                CursorSet::new(12),
                CursorSet::new(32),
                1000,
            )
            .unwrap();
        let wal_path = journal.append(doc_path, &tx1).unwrap();
        assert!(wal_path.starts_with(ws.join(".glcode/recovery")));
        assert_eq!(wal_path.extension().and_then(|e| e.to_str()), Some("wal"));

        let end_before = live_buf.len_bytes();
        let tx2 = tree
            .apply(
                &mut live_buf,
                "append comment",
                vec![TextEdit::insert(end_before, "// end\n")],
                CursorSet::new(32),
                CursorSet::new(end_before + "// end\n".len()),
                2000,
            )
            .unwrap();
        journal.append(doc_path, &tx2).unwrap();

        // Simulate crash leaving a torn/truncated JSON line at the end of the WAL.
        {
            let mut f = OpenOptions::new().append(true).open(&wal_path).unwrap();
            f.write_all(b"{\"doc_path\":\"src/main.rs\",\"transaction\":{\"id\":99")
                .unwrap();
        }

        let recovered = journal
            .recover_document(doc_path, disk_content)
            .unwrap()
            .expect("should recover unsaved edits");
        assert_eq!(recovered.replayed_transactions, 2);
        assert_eq!(recovered.skipped_corrupt_entries, 1);
        assert_eq!(recovered.buffer.to_string(), live_buf.to_string());

        journal.clear(doc_path).unwrap();
        assert!(journal.replay(doc_path).unwrap().is_empty());

        let _ = fs::remove_dir_all(&ws);
    }

    #[test]
    fn local_history_snapshots_diff_restore_and_30_day_pruning() {
        let ws = temp_workspace("history");
        let store = LocalHistoryStore::new(&ws);
        let doc = Path::new("app/handler.go");

        let day = 86_400i64;
        let now = 1_750_000_000i64;

        let r_old = store
            .snapshot_at(
                doc,
                "package main\nfunc v1() {}\n",
                "initial",
                now - 45 * day,
            )
            .unwrap();
        let r_mid = store
            .snapshot_at(
                doc,
                "package main\nfunc v2() {\n\tprintln(1)\n}\n",
                "mid",
                now - 10 * day,
            )
            .unwrap();
        let r_new = store
            .snapshot_at(
                doc,
                "package main\nfunc v2() {\n\tprintln(2)\n}\n",
                "latest",
                now - day,
            )
            .unwrap();

        let revs = store.list_revisions(doc).unwrap();
        assert_eq!(revs.len(), 3);
        assert_eq!(revs[0].id, r_new.id);
        assert_eq!(revs[2].id, r_old.id);

        assert_eq!(
            store.restore(doc, &r_old.id).unwrap(),
            "package main\nfunc v1() {}\n"
        );

        let diff = store.diff(doc, &r_mid.id, &r_new.id).unwrap();
        assert!(diff
            .iter()
            .any(|d| d.kind == DiffLineKind::Removed && d.text.contains("println(1)")));
        assert!(diff
            .iter()
            .any(|d| d.kind == DiffLineKind::Added && d.text.contains("println(2)")));

        // Prune revisions older than 30 days -> removes r_old, preserves r_mid & r_new.
        let pruned = store.prune_expired(now).unwrap();
        assert_eq!(pruned, 1);

        let remaining = store.list_revisions(doc).unwrap();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().all(|r| r.id != r_old.id));
        assert!(store.restore(doc, &r_old.id).is_err());

        let _ = fs::remove_dir_all(&ws);
    }
}
