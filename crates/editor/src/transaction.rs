//! Atomic text edits, transactions, branching undo/redo tree with typing coalescing,
//! and multi-file workspace edits for LSP, formatters, and AI agents.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::cursor::{CursorSet, Selection};
use crate::rope::{RopeBuffer, Utf16Position};

/// Errors returned when validating or applying transactional edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EditError {
    OutOfBounds {
        start: usize,
        end: usize,
        len: usize,
    },
    InvalidUtf8Boundary {
        offset: usize,
    },
    OverlappingEdits {
        prev_end: usize,
        next_start: usize,
    },
    DocumentNotFound {
        path: PathBuf,
    },
    ReadOnly,
    InvalidBranch {
        branch: usize,
        available: usize,
    },
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::OutOfBounds { start, end, len } => {
                write!(f, "edit range {start}..{end} is out of bounds for buffer length {len}")
            }
            EditError::InvalidUtf8Boundary { offset } => {
                write!(f, "edit byte offset {offset} is not on a UTF-8 character boundary")
            }
            EditError::OverlappingEdits {
                prev_end,
                next_start,
            } => write!(
                f,
                "overlapping edits in transaction: previous ended at {prev_end}, next starts at {next_start}"
            ),
            EditError::DocumentNotFound { path } => {
                write!(f, "document not found in workspace edit set: {}", path.display())
            }
            EditError::ReadOnly => write!(f, "document is read-only"),
            EditError::InvalidBranch { branch, available } => {
                write!(f, "invalid undo branch {branch} (available: {available})")
            }
        }
    }
}

impl std::error::Error for EditError {}

/// Single atomic byte-range replacement in pre-edit document coordinates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub start: usize,
    pub end: usize,
    pub new_text: String,
}

impl TextEdit {
    pub fn new(start: usize, end: usize, new_text: impl Into<String>) -> Self {
        Self {
            start,
            end,
            new_text: new_text.into(),
        }
    }

    pub fn insert(offset: usize, text: impl Into<String>) -> Self {
        Self {
            start: offset,
            end: offset,
            new_text: text.into(),
        }
    }

    pub fn delete(start: usize, end: usize) -> Self {
        Self {
            start,
            end,
            new_text: String::new(),
        }
    }
}

/// Atomic grouped edit transaction recorded in `UndoTree` and crash-recovery WAL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transaction {
    pub id: u64,
    pub label: String,
    pub edits: Vec<TextEdit>,
    pub before_cursors: CursorSet,
    pub after_cursors: CursorSet,
    pub timestamp_ms: u64,
}

/// Validates and sorts a batch of pre-edit `TextEdit`s, rejecting out-of-bounds,
/// non-UTF-8-boundary, or overlapping edits.
pub fn validate_and_sort_edits(
    rope: &RopeBuffer,
    edits: &[TextEdit],
) -> Result<Vec<TextEdit>, EditError> {
    let len = rope.len_bytes();
    let mut sorted = edits.to_vec();
    for e in &sorted {
        if e.start > e.end || e.end > len {
            return Err(EditError::OutOfBounds {
                start: e.start,
                end: e.end,
                len,
            });
        }
        if !rope.is_char_boundary(e.start) {
            return Err(EditError::InvalidUtf8Boundary { offset: e.start });
        }
        if !rope.is_char_boundary(e.end) {
            return Err(EditError::InvalidUtf8Boundary { offset: e.end });
        }
    }

    sorted.sort_by_key(|e| (e.start, e.end));
    for pair in sorted.windows(2) {
        if pair[0].end > pair[1].start {
            return Err(EditError::OverlappingEdits {
                prev_end: pair[0].end,
                next_start: pair[1].start,
            });
        }
    }
    Ok(sorted)
}

/// Atomically applies `edits` (in pre-edit coordinates) to `rope`, returning the exact
/// inverse `Vec<TextEdit>` that restores the original buffer state.
pub fn apply_edits(rope: &mut RopeBuffer, edits: &[TextEdit]) -> Result<Vec<TextEdit>, EditError> {
    let sorted = validate_and_sort_edits(rope, edits)?;
    if sorted.is_empty() {
        return Ok(Vec::new());
    }

    // Build exact inverse edits in post-edit coordinates before mutating.
    let mut inverse = Vec::with_capacity(sorted.len());
    let mut delta: isize = 0;
    for e in &sorted {
        let old_text = rope.slice(e.start..e.end);
        let new_start = (e.start as isize + delta) as usize;
        let new_end = new_start + e.new_text.len();
        inverse.push(TextEdit {
            start: new_start,
            end: new_end,
            new_text: old_text,
        });
        delta += e.new_text.len() as isize - (e.end - e.start) as isize;
    }

    // Apply edits in reverse offset order.
    for e in sorted.iter().rev() {
        rope.replace(e.start..e.end, &e.new_text);
    }

    Ok(inverse)
}

/// Shifts a byte offset through a sorted, non-overlapping list of pre-edit `TextEdit`s.
pub fn map_offset_through_edits(offset: usize, sorted_edits: &[TextEdit]) -> usize {
    let mut delta: isize = 0;
    for e in sorted_edits {
        if e.end <= offset {
            delta += e.new_text.len() as isize - (e.end - e.start) as isize;
        } else if e.start < offset {
            // Offset was inside the replaced range; place at end of replacement.
            return (e.start as isize + delta) as usize + e.new_text.len();
        } else {
            break;
        }
    }
    (offset as isize + delta).max(0) as usize
}

/// Maps all cursors in `cursors` through a sorted batch of edits.
pub fn map_cursors_through_edits(cursors: &CursorSet, sorted_edits: &[TextEdit]) -> CursorSet {
    let mapped = cursors
        .selections()
        .iter()
        .map(|s| {
            Selection::new(
                map_offset_through_edits(s.anchor, sorted_edits),
                map_offset_through_edits(s.head, sorted_edits),
            )
        })
        .collect();
    CursorSet::from_selections(mapped)
}

/// Node in the branching `UndoTree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoNode {
    pub id: u64,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub active_child: Option<usize>,
    pub transaction: Option<Transaction>,
    pub inverse_edits: Vec<TextEdit>,
    coalescible_insert: bool,
}

/// Branching undo/redo history tree with consecutive single-character insert coalescing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoTree {
    nodes: Vec<UndoNode>,
    current: usize,
    next_tx_id: u64,
    coalesce_window_ms: u64,
    coalesce_broken: bool,
    /// Approximate bytes of text held by all nodes (edits and their inverses).
    #[serde(default)]
    history_bytes: usize,
}

impl Default for UndoTree {
    fn default() -> Self {
        Self::new()
    }
}

impl UndoTree {
    pub const DEFAULT_COALESCE_WINDOW_MS: u64 = 1_000;

    pub fn new() -> Self {
        Self::with_coalesce_window(Self::DEFAULT_COALESCE_WINDOW_MS)
    }

    pub fn with_coalesce_window(coalesce_window_ms: u64) -> Self {
        let root = UndoNode {
            id: 0,
            parent: None,
            children: Vec::new(),
            active_child: None,
            transaction: None,
            inverse_edits: Vec::new(),
            coalescible_insert: false,
        };
        Self {
            nodes: vec![root],
            current: 0,
            next_tx_id: 1,
            coalesce_window_ms,
            coalesce_broken: false,
            history_bytes: 0,
        }
    }

    /// Most undo steps kept; older ones are dropped.
    pub const MAX_NODES: usize = 5_000;
    /// Most text kept in the history. Every step stores its edits and their inverses, so a
    /// reformat or Replace All of a large file costs twice its size per step: unbounded, the
    /// history of a long session grew without limit.
    pub const MAX_BYTES: usize = 64 * 1024 * 1024;

    pub fn current_id(&self) -> u64 {
        self.nodes[self.current].id
    }

    pub fn current_index(&self) -> usize {
        self.current
    }

    pub fn nodes(&self) -> &[UndoNode] {
        &self.nodes
    }

    pub fn can_undo(&self) -> bool {
        self.nodes[self.current].parent.is_some()
    }

    pub fn can_redo(&self) -> bool {
        !self.nodes[self.current].children.is_empty()
    }

    /// Number of redo branches descending from the current history state.
    pub fn branch_count(&self) -> usize {
        self.nodes[self.current].children.len()
    }

    /// Forces the next edit to start a new undo entry instead of coalescing.
    pub fn break_coalescing(&mut self) {
        self.coalesce_broken = true;
    }

    /// Atomically applies `edits` to `rope` and records the transaction in the undo tree.
    ///
    /// Consecutive single-character typing insertions at adjacent offsets within
    /// `coalesce_window_ms` are merged into one undo step while returning the individual
    /// applied `Transaction` (suitable for WAL journaling).
    pub fn apply(
        &mut self,
        rope: &mut RopeBuffer,
        label: impl Into<String>,
        edits: Vec<TextEdit>,
        before_cursors: CursorSet,
        after_cursors: CursorSet,
        timestamp_ms: u64,
    ) -> Result<Transaction, EditError> {
        let label = label.into();
        let sorted = validate_and_sort_edits(rope, &edits)?;
        let inverse_edits = apply_edits(rope, &sorted)?;

        let tx_id = self.next_tx_id;
        self.next_tx_id += 1;

        let applied_tx = Transaction {
            id: tx_id,
            label: label.clone(),
            edits: sorted,
            before_cursors,
            after_cursors,
            timestamp_ms,
        };

        let is_single_char_insert = is_coalescible_single_char_insert(&applied_tx);

        if is_single_char_insert && self.try_coalesce(&applied_tx) {
            return Ok(applied_tx);
        }

        let new_idx = self.nodes.len();
        let parent_idx = self.current;
        let node = UndoNode {
            id: tx_id,
            parent: Some(parent_idx),
            children: Vec::new(),
            active_child: None,
            transaction: Some(applied_tx.clone()),
            inverse_edits,
            coalescible_insert: is_single_char_insert,
        };
        self.history_bytes += node_bytes(&node);
        self.nodes.push(node);
        self.nodes[parent_idx].children.push(new_idx);
        self.nodes[parent_idx].active_child = Some(new_idx);
        self.current = new_idx;
        self.coalesce_broken = false;
        if self.nodes.len() > Self::MAX_NODES || self.history_bytes > Self::MAX_BYTES {
            self.prune();
        }

        Ok(applied_tx)
    }

    /// Drops the oldest steps until the history is at most ~3/4 of either limit. Keeps the
    /// current undo path (newest first) and the redo chain along the active branch; other
    /// branches are dropped. The new root takes the id of the newest dropped step on the path
    /// (it stands for that state), so a document saved there is still clean after undoing
    /// back to it.
    fn prune(&mut self) {
        let max_nodes = Self::MAX_NODES * 3 / 4;
        let max_bytes = Self::MAX_BYTES * 3 / 4;
        // Redo chain from the current node along the active branch.
        let mut redo = Vec::new();
        let mut at = self.current;
        while let Some(next) = self.nodes[at]
            .active_child
            .or_else(|| self.nodes[at].children.last().copied())
        {
            redo.push(next);
            at = next;
        }
        let mut kept_bytes: usize = redo.iter().map(|&i| node_bytes(&self.nodes[i])).sum();
        let mut undo = Vec::new(); // newest first
        let mut at = self.current;
        while let Some(parent) = self.nodes[at].parent {
            let bytes = node_bytes(&self.nodes[at]);
            let full = undo.len() + redo.len() + 1 >= max_nodes || kept_bytes + bytes > max_bytes;
            // Always keep at least the current step undoable.
            if full && !undo.is_empty() {
                break;
            }
            kept_bytes += bytes;
            undo.push(at);
            at = parent;
        }
        let new_root_id = self.nodes[at].id;

        let old = std::mem::take(&mut self.nodes);
        let order: Vec<usize> = undo.iter().rev().chain(redo.iter()).copied().collect();
        let mut nodes = Vec::with_capacity(order.len() + 1);
        nodes.push(UndoNode {
            id: new_root_id,
            parent: None,
            children: Vec::new(),
            active_child: None,
            transaction: None,
            inverse_edits: Vec::new(),
            coalescible_insert: false,
        });
        let mut old = old.into_iter().map(Some).collect::<Vec<_>>();
        for (pos, &old_idx) in order.iter().enumerate() {
            let mut node = old[old_idx].take().expect("each node kept once");
            let new_idx = pos + 1;
            node.parent = Some(pos);
            node.children.clear();
            node.active_child = None;
            nodes[pos].children.push(new_idx);
            nodes[pos].active_child = Some(new_idx);
            nodes.push(node);
        }
        self.current = undo.len();
        self.history_bytes = kept_bytes;
        self.nodes = nodes;
    }

    fn try_coalesce(&mut self, incoming: &Transaction) -> bool {
        if self.coalesce_broken || self.current == 0 {
            return false;
        }
        let cur = &mut self.nodes[self.current];
        if !cur.coalescible_insert || !cur.children.is_empty() {
            return false;
        }
        let Some(prev_tx) = cur.transaction.as_mut() else {
            return false;
        };
        if prev_tx.label != incoming.label
            || prev_tx.edits.len() != 1
            || cur.inverse_edits.len() != 1
        {
            return false;
        }
        if incoming.timestamp_ms.saturating_sub(prev_tx.timestamp_ms) > self.coalesce_window_ms {
            return false;
        }
        let prev_edit = &mut prev_tx.edits[0];
        let new_edit = &incoming.edits[0];
        let expected_offset = prev_edit.start + prev_edit.new_text.len();
        if new_edit.start != expected_offset {
            return false;
        }

        // Merge into the current undo node.
        self.history_bytes += new_edit.new_text.len();
        prev_edit.new_text.push_str(&new_edit.new_text);
        cur.inverse_edits[0].end += new_edit.new_text.len();
        prev_tx.after_cursors = incoming.after_cursors.clone();
        prev_tx.timestamp_ms = incoming.timestamp_ms;
        true
    }

    /// Undoes the current node, restoring `rope` and returning the pre-edit `CursorSet`.
    pub fn undo(&mut self, rope: &mut RopeBuffer) -> Result<Option<CursorSet>, EditError> {
        let Some(parent_idx) = self.nodes[self.current].parent else {
            return Ok(None);
        };
        let cur_idx = self.current;
        let inv = self.nodes[cur_idx].inverse_edits.clone();
        let before_cursors = self.nodes[cur_idx]
            .transaction
            .as_ref()
            .map(|tx| tx.before_cursors.clone())
            .unwrap_or_default();

        apply_edits(rope, &inv)?;
        self.nodes[parent_idx].active_child = Some(cur_idx);
        self.current = parent_idx;
        self.coalesce_broken = true;
        Ok(Some(before_cursors))
    }

    /// Redoes along the active (most recently visited) branch from the current node.
    pub fn redo(&mut self, rope: &mut RopeBuffer) -> Result<Option<CursorSet>, EditError> {
        let child_idx = self.nodes[self.current]
            .active_child
            .or_else(|| self.nodes[self.current].children.last().copied());
        let Some(child_idx) = child_idx else {
            return Ok(None);
        };
        self.redo_to_node(rope, child_idx)
    }

    /// Redoes along an explicit child branch index (`0..self.branch_count()`).
    pub fn redo_branch(
        &mut self,
        rope: &mut RopeBuffer,
        branch_idx: usize,
    ) -> Result<Option<CursorSet>, EditError> {
        let available = self.nodes[self.current].children.len();
        let Some(&child_idx) = self.nodes[self.current].children.get(branch_idx) else {
            return Err(EditError::InvalidBranch {
                branch: branch_idx,
                available,
            });
        };
        self.redo_to_node(rope, child_idx)
    }

    fn redo_to_node(
        &mut self,
        rope: &mut RopeBuffer,
        child_idx: usize,
    ) -> Result<Option<CursorSet>, EditError> {
        let tx = self.nodes[child_idx]
            .transaction
            .as_ref()
            .expect("non-root undo node must contain transaction")
            .clone();
        apply_edits(rope, &tx.edits)?;
        self.nodes[self.current].active_child = Some(child_idx);
        self.current = child_idx;
        self.coalesce_broken = true;
        Ok(Some(tx.after_cursors))
    }
}

fn node_bytes(node: &UndoNode) -> usize {
    let edits = node.transaction.as_ref().map_or(0, |tx| {
        tx.edits.iter().map(|e| e.new_text.len()).sum::<usize>()
    });
    let inverse: usize = node.inverse_edits.iter().map(|e| e.new_text.len()).sum();
    // Fixed per-step overhead (cursor sets, labels, offsets).
    edits + inverse + 64
}

fn is_coalescible_single_char_insert(tx: &Transaction) -> bool {
    if tx.edits.len() != 1 || tx.before_cursors.len() != 1 || tx.after_cursors.len() != 1 {
        return false;
    }
    let e = &tx.edits[0];
    if e.start != e.end {
        return false;
    }
    let mut chars = e.new_text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => ch != '\n' && ch != '\r',
        _ => false,
    }
}

/// LSP-style UTF-16 range text edit used in workspace edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceTextEdit {
    pub start: Utf16Position,
    pub end: Utf16Position,
    pub new_text: String,
}

/// Edits targeting a single file inside a `WorkspaceEdit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEditBatch {
    pub path: PathBuf,
    #[serde(default)]
    pub byte_edits: Vec<TextEdit>,
    #[serde(default)]
    pub utf16_edits: Vec<WorkspaceTextEdit>,
}

/// Atomic multi-file workspace edit batch (from LSP rename/code-action, formatter, or AI agent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEdit {
    pub label: String,
    pub files: Vec<FileEditBatch>,
}

/// Result of applying a `WorkspaceEdit` to one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceEditResult {
    pub path: PathBuf,
    pub applied_count: usize,
    pub transaction: Transaction,
}

/// Mutable document entry passed to `apply_workspace_edits`.
pub struct WorkspaceDocument<'a> {
    pub buffer: &'a mut RopeBuffer,
    pub undo_tree: &'a mut UndoTree,
    pub cursors: &'a mut CursorSet,
}

/// Atomically validates and applies a `WorkspaceEdit` across multiple documents.
///
/// Validation is strictly all-or-nothing: if any document is missing or any edit is
/// invalid/overlapping, no document is mutated.
pub fn apply_workspace_edits(
    documents: &mut HashMap<PathBuf, WorkspaceDocument<'_>>,
    workspace_edit: &WorkspaceEdit,
    timestamp_ms: u64,
) -> Result<Vec<WorkspaceEditResult>, EditError> {
    // Phase 1: resolve and validate all edits across all files before mutating anything.
    let mut planned: Vec<(PathBuf, Vec<TextEdit>)> = Vec::with_capacity(workspace_edit.files.len());
    for batch in &workspace_edit.files {
        let Some(doc) = documents.get(&batch.path) else {
            return Err(EditError::DocumentNotFound {
                path: batch.path.clone(),
            });
        };
        let mut combined = batch.byte_edits.clone();
        for u16_edit in &batch.utf16_edits {
            let start = doc.buffer.utf16_pos_to_byte(u16_edit.start);
            let end = doc.buffer.utf16_pos_to_byte(u16_edit.end);
            combined.push(TextEdit {
                start,
                end,
                new_text: u16_edit.new_text.clone(),
            });
        }
        let sorted = validate_and_sort_edits(doc.buffer, &combined)?;
        planned.push((batch.path.clone(), sorted));
    }

    // Phase 2: apply transactions atomically to each document.
    let mut results = Vec::with_capacity(planned.len());
    for (path, edits) in planned {
        let doc = documents
            .get_mut(&path)
            .expect("validated document must exist");
        doc.undo_tree.break_coalescing();
        let before_cursors = doc.cursors.clone();
        let after_cursors = map_cursors_through_edits(&before_cursors, &edits);
        let applied_count = edits.len();
        let tx = doc.undo_tree.apply(
            doc.buffer,
            workspace_edit.label.clone(),
            edits,
            before_cursors,
            after_cursors.clone(),
            timestamp_ms,
        )?;
        doc.undo_tree.break_coalescing();
        *doc.cursors = after_cursors;
        results.push(WorkspaceEditResult {
            path,
            applied_count,
            transaction: tx,
        });
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_consecutive_single_char_inserts_into_one_undo_step() {
        let mut rope = RopeBuffer::new();
        let mut tree = UndoTree::new();

        for (i, ch) in "hello".chars().enumerate() {
            let before = CursorSet::new(i);
            let after = CursorSet::new(i + 1);
            tree.apply(
                &mut rope,
                "type",
                vec![TextEdit::insert(i, ch.to_string())],
                before,
                after,
                1000 + (i as u64) * 50,
            )
            .unwrap();
        }
        assert_eq!(rope.to_string(), "hello");
        // All 5 single-char inserts coalesced into 1 non-root node.
        assert_eq!(tree.nodes().len(), 2);

        let restored_cursors = tree.undo(&mut rope).unwrap().unwrap();
        assert_eq!(rope.to_string(), "");
        assert_eq!(restored_cursors, CursorSet::new(0));

        let redone_cursors = tree.redo(&mut rope).unwrap().unwrap();
        assert_eq!(rope.to_string(), "hello");
        assert_eq!(redone_cursors, CursorSet::new(5));
    }

    #[test]
    fn history_is_bounded_and_the_kept_steps_still_undo_correctly() {
        let mut rope = RopeBuffer::new();
        let mut tree = UndoTree::new();
        let steps = UndoTree::MAX_NODES + 100;
        for i in 0..steps {
            // Separate steps (newline inserts never coalesce).
            tree.apply(
                &mut rope,
                "enter",
                vec![TextEdit::insert(i, "\n")],
                CursorSet::new(i),
                CursorSet::new(i + 1),
                i as u64 * 10_000,
            )
            .unwrap();
        }
        assert!(tree.nodes().len() <= UndoTree::MAX_NODES);
        assert_eq!(rope.len_bytes(), steps);
        // Undo everything that is left: the text shrinks one step at a time and stops at
        // the state of the newest dropped step.
        let mut undone = 0;
        while tree.can_undo() {
            tree.undo(&mut rope).unwrap();
            undone += 1;
        }
        assert_eq!(rope.len_bytes(), steps - undone);
        assert!(undone >= UndoTree::MAX_NODES / 2);
        // Redo brings the text back completely.
        while tree.can_redo() {
            tree.redo(&mut rope).unwrap();
        }
        assert_eq!(rope.len_bytes(), steps);
    }

    #[test]
    fn huge_steps_are_bounded_by_bytes() {
        let mut rope = RopeBuffer::new();
        let mut tree = UndoTree::new();
        let chunk = "x".repeat(UndoTree::MAX_BYTES / 8);
        for i in 0..12 {
            let at = rope.len_bytes();
            tree.apply(
                &mut rope,
                "paste",
                vec![TextEdit::insert(at, chunk.clone())],
                CursorSet::new(at),
                CursorSet::new(at + chunk.len()),
                i * 10_000,
            )
            .unwrap();
        }
        assert!(tree.history_bytes <= UndoTree::MAX_BYTES);
        assert!(tree.can_undo());
    }

    #[test]
    fn branching_undo_tree_preserves_alternate_history() {
        let mut rope = RopeBuffer::from_str("base");
        let mut tree = UndoTree::new();

        // Branch 0: base -> base_A
        tree.apply(
            &mut rope,
            "branch_a",
            vec![TextEdit::insert(4, "_A")],
            CursorSet::new(4),
            CursorSet::new(6),
            100,
        )
        .unwrap();
        assert_eq!(rope.to_string(), "base_A");

        // Undo back to "base"
        tree.undo(&mut rope).unwrap();
        assert_eq!(rope.to_string(), "base");

        // Branch 1: base -> base_B
        tree.apply(
            &mut rope,
            "branch_b",
            vec![TextEdit::insert(4, "_B")],
            CursorSet::new(4),
            CursorSet::new(6),
            200,
        )
        .unwrap();
        assert_eq!(rope.to_string(), "base_B");

        // Undo back to root: both branches exist!
        tree.undo(&mut rope).unwrap();
        assert_eq!(rope.to_string(), "base");
        assert_eq!(tree.branch_count(), 2);

        // Redo explicitly into branch 0 ("base_A")
        tree.redo_branch(&mut rope, 0).unwrap();
        assert_eq!(rope.to_string(), "base_A");

        // Undo and redo into branch 1 ("base_B")
        tree.undo(&mut rope).unwrap();
        tree.redo_branch(&mut rope, 1).unwrap();
        assert_eq!(rope.to_string(), "base_B");
    }

    #[test]
    fn apply_workspace_edits_is_atomic_and_supports_utf16_lsp_edits() {
        let mut buf_a = RopeBuffer::from_str("func oldName() {}\n// 🚀 oldName\n");
        let mut tree_a = UndoTree::new();
        let mut cur_a = CursorSet::new(0);

        let mut buf_b = RopeBuffer::from_str("oldName()\n");
        let mut tree_b = UndoTree::new();
        let mut cur_b = CursorSet::new(0);

        let path_a = PathBuf::from("a.go");
        let path_b = PathBuf::from("b.go");

        // First test atomicity failure: references missing file c.go -> nothing mutated.
        {
            let mut docs = HashMap::new();
            docs.insert(
                path_a.clone(),
                WorkspaceDocument {
                    buffer: &mut buf_a,
                    undo_tree: &mut tree_a,
                    cursors: &mut cur_a,
                },
            );
            let bad = WorkspaceEdit {
                label: "rename".to_string(),
                files: vec![
                    FileEditBatch {
                        path: path_a.clone(),
                        byte_edits: vec![TextEdit::new(5, 12, "newName")],
                        utf16_edits: vec![],
                    },
                    FileEditBatch {
                        path: PathBuf::from("missing.go"),
                        byte_edits: vec![],
                        utf16_edits: vec![],
                    },
                ],
            };
            assert!(matches!(
                apply_workspace_edits(&mut docs, &bad, 100),
                Err(EditError::DocumentNotFound { .. })
            ));
        }
        assert_eq!(buf_a.to_string(), "func oldName() {}\n// 🚀 oldName\n");

        // Now apply valid multi-file LSP UTF-16 rename across both files.
        let line1_old_start_u16 =
            buf_a.byte_to_utf16_pos(buf_a.to_string().rfind("oldName").unwrap());
        let line1_old_end_u16 =
            Utf16Position::new(line1_old_start_u16.line, line1_old_start_u16.character + 7);

        let mut docs = HashMap::new();
        docs.insert(
            path_a.clone(),
            WorkspaceDocument {
                buffer: &mut buf_a,
                undo_tree: &mut tree_a,
                cursors: &mut cur_a,
            },
        );
        docs.insert(
            path_b.clone(),
            WorkspaceDocument {
                buffer: &mut buf_b,
                undo_tree: &mut tree_b,
                cursors: &mut cur_b,
            },
        );

        let edit = WorkspaceEdit {
            label: "LSP Rename".to_string(),
            files: vec![
                FileEditBatch {
                    path: path_a.clone(),
                    byte_edits: vec![],
                    utf16_edits: vec![
                        WorkspaceTextEdit {
                            start: Utf16Position::new(0, 5),
                            end: Utf16Position::new(0, 12),
                            new_text: "newName".to_string(),
                        },
                        WorkspaceTextEdit {
                            start: line1_old_start_u16,
                            end: line1_old_end_u16,
                            new_text: "newName".to_string(),
                        },
                    ],
                },
                FileEditBatch {
                    path: path_b.clone(),
                    byte_edits: vec![TextEdit::new(0, 7, "newName")],
                    utf16_edits: vec![],
                },
            ],
        };

        let results = apply_workspace_edits(&mut docs, &edit, 500).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(buf_a.to_string(), "func newName() {}\n// 🚀 newName\n");
        assert_eq!(buf_b.to_string(), "newName()\n");
        assert!(tree_a.can_undo());
        tree_a.undo(&mut buf_a).unwrap();
        assert_eq!(buf_a.to_string(), "func oldName() {}\n// 🚀 oldName\n");
    }

    #[test]
    fn rejects_overlapping_out_of_bounds_and_invalid_utf8_edits() {
        let mut rope = RopeBuffer::from_str("a🦀b");
        // Mid-emoji byte offset 2 is not a UTF-8 char boundary.
        assert!(matches!(
            apply_edits(&mut rope, &[TextEdit::new(2, 3, "x")]),
            Err(EditError::InvalidUtf8Boundary { offset: 2 })
        ));
        assert!(matches!(
            apply_edits(&mut rope, &[TextEdit::new(0, 99, "x")]),
            Err(EditError::OutOfBounds { .. })
        ));
        assert!(matches!(
            apply_edits(
                &mut rope,
                &[TextEdit::new(0, 5, "x"), TextEdit::new(1, 6, "y")]
            ),
            Err(EditError::OverlappingEdits { .. })
        ));
        assert_eq!(rope.to_string(), "a🦀b");
    }
}
