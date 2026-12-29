//! `glcode-editor`: backend text editor model for GLCode.
//!
//! Provides a UI-independent, serializable editor core:
//! - [`rope`]: balanced chunked B-tree [`RopeBuffer`] with O(log N) line/byte/char/UTF-16 metrics
//! - [`cursor`]: multi-cursor and rectangular box selection engine ([`CursorSet`], [`Selection`])
//! - [`transaction`]: atomic [`TextEdit`]/[`Transaction`], branching [`UndoTree`], [`apply_workspace_edits`]
//! - [`recovery`]: crash-recovery WAL [`RecoveryJournal`] and 30-day [`LocalHistoryStore`]
//! - [`highlight`]: incremental multi-language [`SyntaxHighlighter`] + [`SemanticTokenOverlay`]
//! - [`structure`]: code folding, file outline, breadcrumbs, sticky scroll, indent guides, [`DisplayMap`]
//! - [`postfix`]: multi-language postfix completion engine (Go, Rust, TypeScript, Python, PHP)
//! - [`templates`]: [`LiveTemplateEngine`], [`surround_with`], [`expand_emmet`], [`detect_language_injections`]
//! - [`large_file`]: O(1)-memory read-only [`LargeFileViewer`] and [`format_hex_view`]

pub mod cursor;
pub mod editing;
pub mod encoding;
pub mod highlight;
pub mod large_file;
pub mod markdown;
pub mod postfix;
pub mod recovery;
pub mod rope;
pub mod structure;
pub mod templates;
pub mod transaction;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

pub use cursor::{CursorSet, MoveDirection, Selection};
pub use editing::{
    block_comment_delims, closing_pair_for, compute_extended_selection, find_all_in_buffer,
    find_matching_bracket, line_comment_prefix, DocumentFindOptions, DocumentMatch, GenerateKind,
};
pub use encoding::{decode_text, encode_text, DecodedText, LineEnding, TextEncoding};
pub use highlight::{
    highlight_line, highlight_text, EditorLanguage, HighlightSpan, LineLexState, SemanticToken,
    SemanticTokenOverlay, SyntaxHighlighter, TokenKind,
};
pub use large_file::{
    format_hex_view, LargeFileInfo, LargeFileViewer, LargeFileWindow, DEFAULT_LARGE_FILE_THRESHOLD,
};
pub use markdown::{
    apply_markdown_format, inlines_to_plain_text, markdown_stats, parse_inlines, parse_markdown,
    toggle_task_checkbox, MarkdownStats, MarkdownViewMode, MdBlock, MdDocument, MdFormatAction,
    MdInline, MdListItem, QuoteKind, TableAlign,
};
pub use postfix::{
    apply_postfix, apply_postfix_for, expand_postfix, expand_postfix_for, suggest_postfix,
    suggest_postfix_for, PostfixCandidate, PostfixEdit, PostfixLanguage, PostfixRegistry,
    PostfixTemplateSpec,
};
pub use recovery::{
    content_hash, diff_lines, DiffLine, DiffLineKind, HistoryRevision, LocalHistoryStore,
    RecoveredDocument, RecoveryJournal, WalEntry, DEFAULT_RETENTION_DAYS,
};
pub use rope::{RopeBuffer, TextSummary, Utf16Position};
pub use structure::{
    breadcrumbs_at_line, compute_folds, compute_outline, indent_guides, sticky_scroll_headers,
    BlockWidget, BlockWidgetKind, BreadcrumbItem, BufferPoint, DisplayMap, DisplayPoint,
    DisplayRowKind, FoldKind, FoldRange, FoldState, IndentGuide, InlayHint, InlayHintKind,
    InlineDebugValue, OutlineItem, OutlineKind, StickyHeader,
};
pub use templates::{
    detect_language_injections, expand_emmet, surround_with, EmmetError, ExpandedTemplate,
    LanguageInjection, LiveTemplate, LiveTemplateEngine, SurroundKind, SurroundResult, TabStop,
};
pub use transaction::{
    apply_edits, apply_workspace_edits, map_cursors_through_edits, map_offset_through_edits,
    EditError, FileEditBatch, TextEdit, Transaction, UndoNode, UndoTree, WorkspaceDocument,
    WorkspaceEdit, WorkspaceEditResult, WorkspaceTextEdit,
};

/// Diagnostic severity level attached to an `EditorDocument`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

/// Diagnostic annotation (from LSP, linter, or static analyzer) displayed in the editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorDiagnostic {
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
}

/// Lightweight filesystem metadata snapshot used to detect external on-disk changes
/// (e.g. `git stash`, `git checkout`, external formatters) with a single `stat()` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskStamp {
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub ino: Option<u64>,
    pub ctime_nsec: Option<(i64, i64)>,
}

impl DiskStamp {
    pub fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        #[cfg(unix)]
        let (ino, ctime_nsec) = {
            use std::os::unix::fs::MetadataExt;
            (Some(meta.ino()), Some((meta.ctime(), meta.ctime_nsec())))
        };
        #[cfg(not(unix))]
        let (ino, ctime_nsec) = (None, None);
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            ino,
            ctime_nsec,
        })
    }
}

/// `true` when `token` is plausibly an Emmet abbreviation rather than code.
///
/// It must start with an HTML element name (or `.`/`#` in HTML): in JS/TS `x*2` or
/// `count>0` are expressions, not markup. In HTML a bare tag name (`div`) expands too.
fn looks_like_emmet(token: &str, html: bool) -> bool {
    const TAGS: &[&str] = &[
        "a",
        "abbr",
        "article",
        "aside",
        "b",
        "blockquote",
        "body",
        "br",
        "button",
        "canvas",
        "code",
        "dd",
        "div",
        "dl",
        "dt",
        "em",
        "fieldset",
        "figure",
        "footer",
        "form",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "head",
        "header",
        "hr",
        "html",
        "i",
        "iframe",
        "img",
        "input",
        "label",
        "legend",
        "li",
        "link",
        "main",
        "meta",
        "nav",
        "ol",
        "option",
        "p",
        "pre",
        "script",
        "section",
        "select",
        "small",
        "span",
        "strong",
        "style",
        "sub",
        "sup",
        "svg",
        "table",
        "tbody",
        "td",
        "textarea",
        "tfoot",
        "th",
        "thead",
        "title",
        "tr",
        "u",
        "ul",
        "video",
    ];
    let first_len = token
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(token.len());
    let head = &token[..first_len];
    let starts_with_tag = TAGS.contains(&head);
    let has_operator = token.contains(['>', '*', '+', '#', '.', '[']);
    if html {
        (starts_with_tag && (has_operator || first_len == token.len()))
            || ((token.starts_with('.') || token.starts_with('#')) && token.len() > 1)
    } else {
        starts_with_tag && has_operator
    }
}

/// Bytes shown from the beginning of a file above the large-file threshold.
pub const LARGE_FILE_PREVIEW_BYTES: usize = 2 * 1024 * 1024;

/// Reads at most `limit` bytes from the start of `path`, cut at the last complete line, as
/// (lossily decoded) text.
fn read_preview(path: &Path, limit: usize) -> io::Result<String> {
    use std::io::Read;
    let mut buf = Vec::with_capacity(limit);
    fs::File::open(path)?
        .take(limit as u64)
        .read_to_end(&mut buf)?;
    if buf.len() == limit {
        if let Some(nl) = buf.iter().rposition(|b| *b == b'\n') {
            buf.truncate(nl + 1);
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// High-level editor document tying together the rope buffer, multi-cursors, branching
/// undo/redo history, folds, incremental syntax + semantic highlighting, diagnostics,
/// inlay hints, inline debug values, block widgets, and disk persistence.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditorDocument {
    pub path: Option<PathBuf>,
    pub language: EditorLanguage,
    pub buffer: RopeBuffer,
    pub cursors: CursorSet,
    pub undo_tree: UndoTree,
    pub folds: FoldState,
    pub highlighter: SyntaxHighlighter,
    pub semantic_overlay: SemanticTokenOverlay,
    pub dirty: bool,
    pub read_only: bool,
    pub large_file: Option<LargeFileInfo>,
    pub diagnostics: Vec<EditorDiagnostic>,
    pub inlay_hints: Vec<InlayHint>,
    pub debug_values: Vec<InlineDebugValue>,
    pub block_widgets: Vec<BlockWidget>,
    /// Encoding the file was read with; saves re-encode with the same encoding and BOM.
    #[serde(default)]
    pub encoding: TextEncoding,
    /// Dominant line terminator detected on open; new lines are inserted with it.
    #[serde(default)]
    pub line_ending: LineEnding,
    /// `true` when the file contained bytes that are invalid in its encoding. Such a document
    /// is opened read-only so saving cannot replace the original bytes with U+FFFD.
    #[serde(default)]
    pub decode_lossy: bool,
    #[serde(skip)]
    selection_history: Vec<Selection>,
    /// Folds are re-derived from the full text lazily ([`Self::refresh_folds_if_stale`]); until
    /// then they are only shifted by inserted/removed lines.
    #[serde(skip)]
    folds_stale: bool,
    #[serde(skip)]
    line_count_cache: usize,
    /// Outline of the current `content_version` (outline, breadcrumbs and sticky scroll are
    /// queried on every caret move and scroll).
    #[serde(skip)]
    outline_cache: std::cell::RefCell<Option<(u64, std::sync::Arc<Vec<OutlineItem>>)>>,
    #[serde(skip)]
    disk_stamp: Option<DiskStamp>,
    #[serde(skip)]
    content_version: u64,
    saved_tx_id: u64,
    large_file_threshold: u64,
}

impl EditorDocument {
    /// Creates an empty in-memory document with the given language.
    pub fn new(language: EditorLanguage) -> Self {
        Self::from_text("", language)
    }

    /// Creates an in-memory document initialized with `text` and `language`.
    pub fn from_text(text: &str, language: EditorLanguage) -> Self {
        let buffer = RopeBuffer::from_str(text);
        let folds = FoldState::from_text(text, language);
        let mut highlighter = SyntaxHighlighter::new(language);
        highlighter.highlight_document(&buffer);
        Self {
            path: None,
            language,
            buffer,
            cursors: CursorSet::new(0),
            undo_tree: UndoTree::new(),
            folds,
            highlighter,
            semantic_overlay: SemanticTokenOverlay::default(),
            dirty: false,
            read_only: false,
            large_file: None,
            diagnostics: Vec::new(),
            inlay_hints: Vec::new(),
            debug_values: Vec::new(),
            block_widgets: Vec::new(),
            encoding: TextEncoding::Utf8,
            line_ending: LineEnding::detect(text),
            decode_lossy: false,
            selection_history: Vec::new(),
            folds_stale: false,
            line_count_cache: 0,
            outline_cache: std::cell::RefCell::new(None),
            disk_stamp: None,
            content_version: 1,
            saved_tx_id: 0,
            large_file_threshold: DEFAULT_LARGE_FILE_THRESHOLD,
        }
    }

    /// Opens a file from disk using [`DEFAULT_LARGE_FILE_THRESHOLD`] (10 MiB).
    ///
    /// Files at or below the threshold are loaded into `RopeBuffer` with syntax highlighting
    /// and folding. Files larger than the threshold open in read-only large-file mode without
    /// loading their contents into memory.
    pub fn open_file(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::open_file_with_threshold(path, DEFAULT_LARGE_FILE_THRESHOLD)
    }

    /// Opens a file from disk with a configurable large-file threshold in bytes.
    pub fn open_file_with_threshold(
        path: impl AsRef<Path>,
        threshold_bytes: u64,
    ) -> io::Result<Self> {
        let path_buf = path.as_ref().to_path_buf();
        let meta = fs::metadata(&path_buf)?;
        let disk_stamp = DiskStamp::of(&path_buf);
        let language = EditorLanguage::from_path(&path_buf);

        if meta.len() > threshold_bytes {
            // Read-only preview of the beginning of the file: bounded memory and time however
            // big the file is (it used to open as an empty buffer).
            let preview = read_preview(&path_buf, LARGE_FILE_PREVIEW_BYTES)?;
            let mut buffer = RopeBuffer::from_str(&preview);
            if buffer.is_empty() {
                buffer = RopeBuffer::new();
            }
            return Ok(Self {
                path: Some(path_buf.clone()),
                language: EditorLanguage::PlainText,
                buffer,
                cursors: CursorSet::new(0),
                undo_tree: UndoTree::new(),
                folds: FoldState::default(),
                highlighter: SyntaxHighlighter::new(language),
                semantic_overlay: SemanticTokenOverlay::default(),
                dirty: false,
                read_only: true,
                large_file: Some(LargeFileInfo {
                    path: path_buf,
                    size_bytes: meta.len(),
                    threshold_bytes,
                }),
                diagnostics: Vec::new(),
                inlay_hints: Vec::new(),
                debug_values: Vec::new(),
                block_widgets: Vec::new(),
                encoding: TextEncoding::Utf8,
                line_ending: LineEnding::Lf,
                decode_lossy: false,
                selection_history: Vec::new(),
                folds_stale: false,
                line_count_cache: 0,
                outline_cache: std::cell::RefCell::new(None),
                disk_stamp,
                content_version: 1,
                saved_tx_id: 0,
                large_file_threshold: threshold_bytes,
            });
        }

        let bytes = fs::read(&path_buf)?;
        let decoded = decode_text(&bytes);
        let mut doc = Self::from_text(&decoded.text, language);
        doc.path = Some(path_buf);
        doc.disk_stamp = disk_stamp;
        doc.large_file_threshold = threshold_bytes;
        doc.encoding = decoded.encoding;
        doc.decode_lossy = decoded.lossy;
        // Never let a save replace undecodable bytes with U+FFFD.
        doc.read_only = decoded.lossy;
        Ok(doc)
    }

    /// Returns the last observed filesystem metadata stamp when loaded from or saved to disk.
    pub fn disk_stamp(&self) -> Option<DiskStamp> {
        self.disk_stamp
    }

    /// Updates the remembered disk stamp (e.g. when disk metadata changed without content changes).
    pub fn set_disk_stamp(&mut self, stamp: Option<DiskStamp>) {
        self.disk_stamp = stamp;
    }

    /// Monotonically increasing version counter incremented on every buffer edit, undo, redo, or reload.
    pub fn content_version(&self) -> u64 {
        self.content_version
    }

    /// Returns `true` if this document is backed by lazy read-only large-file mode.
    pub fn is_large_file(&self) -> bool {
        self.large_file.is_some()
    }

    /// Opens an O(1)-memory [`LargeFileViewer`] when this document is in large-file mode
    /// (or has a backing path on disk).
    pub fn open_large_viewer(&self) -> io::Result<Option<LargeFileViewer>> {
        if let Some(ref info) = self.large_file {
            return Ok(Some(LargeFileViewer::open(&info.path)?));
        }
        if let Some(ref p) = self.path {
            return Ok(Some(LargeFileViewer::open(p)?));
        }
        Ok(None)
    }

    /// Inserts `text` across all active cursors atomically via `UndoTree`.
    pub fn insert_text(&mut self, text: &str, timestamp_ms: u64) -> Result<Transaction, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let text = &*self.normalize_newlines(text);
        self.cursors.clamp_to_buffer(&self.buffer);
        self.cursors.merge_overlapping();

        let before_cursors = self.cursors.clone();
        let edits: Vec<TextEdit> = before_cursors
            .selections()
            .iter()
            .map(|sel| TextEdit::new(sel.start(), sel.end(), text))
            .collect();

        let mut delta: isize = 0;
        let mut new_sels = Vec::with_capacity(edits.len());
        let mut min_new_start = usize::MAX;
        let mut max_new_end = 0usize;
        for edit in &edits {
            let new_start = (edit.start as isize + delta).max(0) as usize;
            let pos = new_start + edit.new_text.len();
            min_new_start = min_new_start.min(new_start);
            max_new_end = max_new_end.max(pos);
            new_sels.push(Selection::caret(pos));
            delta += edit.new_text.len() as isize - (edit.end - edit.start) as isize;
        }
        let after_cursors = CursorSet::from_selections(new_sels);

        let tx = self.undo_tree.apply(
            &mut self.buffer,
            "insert",
            edits,
            before_cursors,
            after_cursors.clone(),
            timestamp_ms,
        )?;
        self.cursors = after_cursors;
        let buf_len = self.buffer.len_bytes();
        let first_line = if min_new_start == usize::MAX {
            0
        } else {
            self.buffer.byte_to_line(min_new_start.min(buf_len))
        };
        let last_line = self.buffer.byte_to_line(max_new_end.min(buf_len));
        self.on_buffer_mutated(first_line, last_line);
        Ok(tx)
    }

    /// Deletes backward across all active cursors atomically via `UndoTree`.
    pub fn delete_backward(&mut self, timestamp_ms: u64) -> Result<Transaction, EditError> {
        self.delete_at_cursors(
            "delete_backward",
            |buffer, pos| {
                if pos == 0 {
                    pos..pos
                } else if pos >= 2 && buffer.slice(pos - 2..pos) == "\r\n" {
                    pos - 2..pos
                } else {
                    buffer.prev_char_boundary(pos)..pos
                }
            },
            timestamp_ms,
        )
    }

    /// Deletes forward (the Delete key) across all active cursors atomically: each selection
    /// is removed, each caret deletes the character (or CRLF) after it.
    ///
    /// The GUI used to emulate this as "move right, then backspace" based on the primary
    /// cursor alone, so with several cursors it deleted the wrong characters (a caret at the
    /// end of the buffer still removed the character before it; secondary selections were
    /// collapsed and their neighbours deleted instead).
    pub fn delete_forward(&mut self, timestamp_ms: u64) -> Result<Transaction, EditError> {
        self.delete_at_cursors(
            "delete_forward",
            |buffer, pos| {
                let len = buffer.len_bytes();
                if pos >= len {
                    pos..pos
                } else if pos + 2 <= len && buffer.slice(pos..pos + 2) == "\r\n" {
                    pos..pos + 2
                } else {
                    pos..buffer.next_char_boundary(pos)
                }
            },
            timestamp_ms,
        )
    }

    /// Deletes every non-empty selection, and `caret_range(buffer, pos)` for each caret, in one
    /// undo step; overlapping ranges are merged and every cursor ends at its range start.
    fn delete_at_cursors(
        &mut self,
        label: &str,
        caret_range: impl Fn(&RopeBuffer, usize) -> std::ops::Range<usize>,
        timestamp_ms: u64,
    ) -> Result<Transaction, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        self.cursors.clamp_to_buffer(&self.buffer);
        self.cursors.merge_overlapping();

        let before_cursors = self.cursors.clone();
        let raw_ranges: Vec<std::ops::Range<usize>> = before_cursors
            .selections()
            .iter()
            .map(|sel| {
                if sel.is_empty() {
                    caret_range(&self.buffer, sel.start())
                } else {
                    sel.start()..sel.end()
                }
            })
            .collect();

        let mut merged_deletes: Vec<std::ops::Range<usize>> = Vec::new();
        for r in &raw_ranges {
            if r.start == r.end {
                continue;
            }
            if let Some(last) = merged_deletes.last_mut() {
                if r.start <= last.end {
                    last.end = last.end.max(r.end);
                    continue;
                }
            }
            merged_deletes.push(r.clone());
        }

        let edits: Vec<TextEdit> = merged_deletes
            .iter()
            .map(|r| TextEdit::delete(r.start, r.end))
            .collect();

        let mut new_sels = Vec::with_capacity(raw_ranges.len());
        for r in &raw_ranges {
            let mut shift = 0usize;
            for del in &merged_deletes {
                if del.end <= r.start {
                    shift += del.end - del.start;
                } else if del.start < r.start {
                    shift += r.start - del.start;
                }
            }
            new_sels.push(Selection::caret(r.start.saturating_sub(shift)));
        }
        let after_cursors = CursorSet::from_selections(new_sels);

        self.undo_tree.break_coalescing();
        let tx = self.undo_tree.apply(
            &mut self.buffer,
            label,
            edits,
            before_cursors,
            after_cursors.clone(),
            timestamp_ms,
        )?;
        self.cursors = after_cursors;
        let buf_len = self.buffer.len_bytes();
        let first_line = self
            .cursors
            .selections()
            .iter()
            .map(|s| self.buffer.byte_to_line(s.start().min(buf_len)))
            .min()
            .unwrap_or(0);
        let last_line = self
            .cursors
            .selections()
            .iter()
            .map(|s| self.buffer.byte_to_line(s.end().min(buf_len)))
            .max()
            .unwrap_or(first_line);
        self.on_buffer_mutated(first_line, last_line);
        Ok(tx)
    }

    /// Applies an explicit batch of `TextEdit`s atomically through `UndoTree`.
    pub fn apply_edits(
        &mut self,
        label: impl Into<String>,
        edits: Vec<TextEdit>,
        timestamp_ms: u64,
    ) -> Result<Transaction, EditError> {
        self.apply_edits_placing_cursors(label, edits, timestamp_ms, |cursors| cursors)
    }

    /// [`Self::apply_edits`] with the carets that the edits move passed through `place`, which
    /// sets where they end up, also after a redo.
    fn apply_edits_placing_cursors(
        &mut self,
        label: impl Into<String>,
        edits: Vec<TextEdit>,
        timestamp_ms: u64,
        place: impl FnOnce(CursorSet) -> CursorSet,
    ) -> Result<Transaction, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        // Inserted line breaks follow the document's line ending (Enter, templates, generated
        // code and pasted LF text must not create mixed endings in a CRLF file).
        let edits: Vec<TextEdit> = if self.line_ending == LineEnding::CrLf {
            edits
                .into_iter()
                .map(|mut e| {
                    e.new_text = self.normalize_newlines(&e.new_text).into_owned();
                    e
                })
                .collect()
        } else {
            edits
        };
        // Validate before any offset arithmetic below (`end - start` underflows for an
        // inverted range).
        let sorted_for_cursor = transaction::validate_and_sort_edits(&self.buffer, &edits)?;
        let before_cursors = self.cursors.clone();

        let mut delta: isize = 0;
        let mut min_new_start = usize::MAX;
        let mut max_new_end = 0usize;
        for edit in &sorted_for_cursor {
            let new_start = (edit.start as isize + delta).max(0) as usize;
            let new_end = new_start + edit.new_text.len();
            min_new_start = min_new_start.min(new_start);
            max_new_end = max_new_end.max(new_end);
            delta += edit.new_text.len() as isize - (edit.end - edit.start) as isize;
        }
        let after_cursors = place(map_cursors_through_edits(
            &before_cursors,
            &sorted_for_cursor,
        ));

        self.undo_tree.break_coalescing();
        let tx = self.undo_tree.apply(
            &mut self.buffer,
            label,
            edits,
            before_cursors,
            after_cursors.clone(),
            timestamp_ms,
        )?;
        self.undo_tree.break_coalescing();
        self.cursors = after_cursors;
        let buf_len = self.buffer.len_bytes();
        let first_line = if min_new_start == usize::MAX {
            0
        } else {
            self.buffer.byte_to_line(min_new_start.min(buf_len))
        };
        let last_line = self.buffer.byte_to_line(max_new_end.min(buf_len));
        self.on_buffer_mutated(first_line, last_line);
        Ok(tx)
    }

    /// Undoes the latest transaction in `UndoTree`. Returns `true` if a step was undone.
    pub fn undo(&mut self) -> Result<bool, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        if let Some(cursors) = self.undo_tree.undo(&mut self.buffer)? {
            self.cursors = cursors;
            self.refresh_derived_views();
            self.dirty = self.undo_tree.current_id() != self.saved_tx_id;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Redoes along the active branch in `UndoTree`. Returns `true` if a step was redone.
    pub fn redo(&mut self) -> Result<bool, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        if let Some(cursors) = self.undo_tree.redo(&mut self.buffer)? {
            self.cursors = cursors;
            self.refresh_derived_views();
            self.dirty = self.undo_tree.current_id() != self.saved_tx_id;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Saves the document back to its on-disk `path`.
    pub fn save(&mut self) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot save a read-only document",
            ));
        }
        let Some(ref path) = self.path else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "document has no backing file path",
            ));
        };
        let content = self.buffer.to_string();
        glcode_common::atomic_write(path, &encode_text(&content, self.encoding))?;
        self.disk_stamp = DiskStamp::of(path);
        self.mark_saved();
        Ok(())
    }

    /// `text` with every line break converted to the document's line ending.
    pub fn normalize_newlines<'t>(&self, text: &'t str) -> std::borrow::Cow<'t, str> {
        if self.line_ending != LineEnding::CrLf || !text.contains('\n') {
            return std::borrow::Cow::Borrowed(text);
        }
        std::borrow::Cow::Owned(text.replace("\r\n", "\n").replace('\n', "\r\n"))
    }

    /// Maps a byte offset inside freshly generated text (with `\n` line breaks) to the
    /// offset it has after [`Self::normalize_newlines`] (each `\n` grows to `\r\n` in CRLF
    /// documents). Used to place the caret/tab stops after inserting templates.
    pub fn normalized_offset(&self, text: &str, offset: usize) -> usize {
        if self.line_ending != LineEnding::CrLf {
            return offset;
        }
        let head = &text.as_bytes()[..offset.min(text.len())];
        let lone_lf = head
            .iter()
            .enumerate()
            .filter(|(i, b)| **b == b'\n' && (*i == 0 || head[i - 1] != b'\r'))
            .count();
        offset + lone_lf
    }

    /// Strips spaces and tabs from the ends of lines (`trim_trailing`) and ends a non-empty text
    /// with a line break (`final_newline`), as one undo step. Lines with a caret keep their
    /// trailing whitespace, since you may be typing there, and so does Markdown, where two
    /// trailing spaces break a line. A caret at the end of the text stays on its line. Returns
    /// whether the text changed.
    pub fn clean_up_whitespace(
        &mut self,
        trim_trailing: bool,
        final_newline: bool,
        timestamp_ms: u64,
    ) -> Result<bool, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let trim_trailing = trim_trailing && self.language != EditorLanguage::Markdown;
        if !trim_trailing && !final_newline {
            return Ok(false);
        }
        let text = self.buffer.to_string();
        let mut edits = Vec::new();
        if trim_trailing {
            let caret_lines: Vec<usize> = self
                .cursors
                .selections()
                .iter()
                .map(|s| self.buffer.byte_to_line(s.head))
                .collect();
            let mut start = 0;
            for (line, raw) in text.split_inclusive('\n').enumerate() {
                let content = raw
                    .strip_suffix('\n')
                    .map_or(raw, |l| l.strip_suffix('\r').unwrap_or(l));
                let kept = content.trim_end_matches([' ', '\t']).len();
                if kept < content.len() && !caret_lines.contains(&line) {
                    edits.push(TextEdit::new(start + kept, start + content.len(), ""));
                }
                start += raw.len();
            }
        }
        // The end of the text before the line break that may be added.
        let end = text.len() - edits.iter().map(|e| e.end - e.start).sum::<usize>();
        if final_newline && !text.is_empty() && !text.ends_with('\n') {
            edits.push(TextEdit::new(
                text.len(),
                text.len(),
                self.line_ending.as_str(),
            ));
        }
        if edits.is_empty() {
            return Ok(false);
        }
        // An insertion at a caret moves the caret past it, onto the new last line: keep it
        // before the line break.
        self.apply_edits_placing_cursors("Clean Up Whitespace", edits, timestamp_ms, |cursors| {
            let kept = cursors
                .selections()
                .iter()
                .map(|s| Selection::new(s.anchor.min(end), s.head.min(end)))
                .collect();
            CursorSet::from_selections(kept)
        })?;
        Ok(true)
    }

    /// Records the current undo node as the saved state.
    ///
    /// Typing coalescing is broken here: otherwise the next keystroke would be merged into the
    /// saved undo node, `current_id` would not change and the edit would not mark the
    /// document dirty (so it could be lost on close or on an external reload).
    fn mark_saved(&mut self) {
        self.undo_tree.break_coalescing();
        self.dirty = false;
        self.saved_tx_id = self.undo_tree.current_id();
    }

    /// Saves the document to `path`, updating `self.path` and detected `self.language`.
    pub fn save_to(&mut self, path: impl AsRef<Path>) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot save a read-only document",
            ));
        }
        let path_buf = path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let content = self.buffer.to_string();
        glcode_common::atomic_write(&path_buf, &encode_text(&content, self.encoding))?;
        self.disk_stamp = DiskStamp::of(&path_buf);
        self.path = Some(path_buf.clone());
        let detected = EditorLanguage::from_path(&path_buf);
        if detected != self.language {
            self.language = detected;
            self.highlighter.set_language(detected);
            self.refresh_derived_views();
        }
        self.mark_saved();
        Ok(())
    }

    /// Saves to disk, clears the crash-recovery WAL, and optionally records a LocalHistory snapshot.
    pub fn save_with_recovery(
        &mut self,
        journal: &RecoveryJournal,
        history: Option<&LocalHistoryStore>,
        label: impl Into<String>,
    ) -> io::Result<()> {
        self.save()?;
        if let Some(ref path) = self.path {
            journal.clear(path)?;
            if let Some(store) = history {
                store.snapshot(path, &self.buffer.to_string(), label)?;
            }
        }
        Ok(())
    }

    /// Reloads buffer content from `self.path` on disk, clearing unsaved state and preserving
    /// cursor `(line, column)` clamped to the reloaded buffer.
    pub fn reload_from_disk(&mut self) -> io::Result<()> {
        let Some(path) = self.path.clone() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "document has no backing file path",
            ));
        };
        let (prev_line, prev_col) = self.buffer.byte_to_line_col(self.cursors.primary().head);
        let reloaded = Self::open_file_with_threshold(&path, self.large_file_threshold)?;
        self.language = reloaded.language;
        self.buffer = reloaded.buffer;
        if self.buffer.is_empty() {
            self.cursors = CursorSet::new(0);
        } else {
            let clamped_line = prev_line.min(self.buffer.line_count().saturating_sub(1));
            let new_head = self.buffer.line_col_to_byte(clamped_line, prev_col);
            self.cursors = CursorSet::new(new_head);
            self.cursors.clamp_to_buffer(&self.buffer);
        }
        self.undo_tree = UndoTree::new();
        self.folds = reloaded.folds;
        self.highlighter = reloaded.highlighter;
        self.semantic_overlay = SemanticTokenOverlay::default();
        self.diagnostics.clear();
        self.inlay_hints.clear();
        self.read_only = reloaded.read_only;
        self.large_file = reloaded.large_file;
        self.encoding = reloaded.encoding;
        self.line_ending = reloaded.line_ending;
        self.decode_lossy = reloaded.decode_lossy;
        self.dirty = false;
        self.saved_tx_id = 0;
        self.disk_stamp = reloaded.disk_stamp;
        self.content_version = self.content_version.wrapping_add(1);
        Ok(())
    }

    /// Returns line-relative highlight spans for 0-based `line`, merging LSP semantic tokens
    /// on top of incremental syntax spans.
    pub fn highlight_line(&self, line: usize) -> Vec<HighlightSpan> {
        let syntax = self.highlighter.line_spans(line);
        if self.semantic_overlay.is_empty() {
            return syntax.to_vec();
        }
        let range = self.buffer.line_byte_range(line);
        self.semantic_overlay
            .merge_line(range.start, range.end - range.start, syntax)
    }

    /// Extracts the hierarchical outline for this document.
    pub fn outline(&self) -> Vec<OutlineItem> {
        self.cached_outline(false).as_ref().clone()
    }

    /// Returns breadcrumbs at the primary cursor's current line.
    pub fn breadcrumbs(&self) -> Vec<BreadcrumbItem> {
        let line = self.buffer.byte_to_line(self.cursors.primary().head);
        breadcrumbs_at_line(&self.cached_outline(true), line)
    }

    /// Returns sticky scroll scope headers for `top_visible_line`.
    pub fn sticky_scroll(&self, top_visible_line: usize, max_headers: usize) -> Vec<StickyHeader> {
        let text = self.buffer.to_string();
        sticky_scroll_headers(
            &text,
            &self.cached_outline(true),
            top_visible_line,
            max_headers,
        )
    }

    /// Builds a `DisplayMap` reflecting current folds, inlay hints, inline debug values,
    /// and block widgets.
    pub fn display_map(&self) -> DisplayMap {
        DisplayMap::build(
            &self.buffer,
            &self.folds,
            &self.inlay_hints,
            &self.debug_values,
            &self.block_widgets,
        )
    }

    /// Detects embedded SQL, HTML, CSS, and regex language injections in this document.
    pub fn detect_injections(&self) -> Vec<LanguageInjection> {
        detect_language_injections(&self.buffer.to_string(), self.language)
    }

    /// Attempts to expand a language-aware postfix template at the primary cursor.
    pub fn expand_postfix_at_primary(
        &mut self,
        timestamp_ms: u64,
    ) -> Result<Option<PostfixEdit>, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let Some(lang) = PostfixLanguage::from_editor_language(self.language) else {
            return Ok(None);
        };
        let head = self.cursors.primary().head;
        let line_idx = self.buffer.byte_to_line(head);
        let line_range = self.buffer.line_byte_range(line_idx);
        let line_text = self.buffer.slice(line_range.clone());
        let cursor_in_line = head.saturating_sub(line_range.start).min(line_text.len());

        let Some(edit) = expand_postfix_for(lang, &line_text, cursor_in_line) else {
            return Ok(None);
        };

        let doc_start = line_range.start + edit.replace_start;
        let doc_end = line_range.start + edit.replace_end;
        let new_caret = doc_start + self.normalized_offset(&edit.replacement, edit.cursor_offset);
        let replacement = self.normalize_newlines(&edit.replacement).into_owned();

        let before = self.cursors.clone();
        let after = CursorSet::new(new_caret);
        self.undo_tree.break_coalescing();
        self.undo_tree.apply(
            &mut self.buffer,
            format!("postfix.{}", edit.template_key),
            vec![TextEdit::new(doc_start, doc_end, replacement.clone())],
            before,
            after.clone(),
            timestamp_ms,
        )?;
        self.undo_tree.break_coalescing();
        self.cursors = after;
        let last_line = self
            .buffer
            .byte_to_line((doc_start + replacement.len()).min(self.buffer.len_bytes()));
        self.on_buffer_mutated(line_idx, last_line);
        Ok(Some(edit))
    }

    /// JetBrains `Ctrl+W`: progressively extends primary selection to enclosing word/expr/block.
    pub fn extend_selection(&mut self) {
        let cur = self.cursors.primary();
        let next = compute_extended_selection(&self.buffer.to_string(), cur.range());
        if next != cur.range() {
            self.selection_history.push(cur);
            self.cursors = CursorSet::from_selections(vec![Selection::new(next.start, next.end)]);
        }
    }

    /// JetBrains `Ctrl+Shift+W`: shrinks selection back through the Extend Selection history.
    pub fn shrink_selection(&mut self) {
        if let Some(prev) = self.selection_history.pop() {
            self.cursors = CursorSet::from_selections(vec![prev]);
        } else {
            let head = self.cursors.primary().head;
            self.cursors = CursorSet::new(head);
        }
    }

    /// Clears the Extend Selection history (called on ordinary cursor movements/edits).
    pub fn reset_selection_history(&mut self) {
        self.selection_history.clear();
    }

    /// Attempts to expand a live template or Emmet abbreviation at primary cursor on Tab.
    pub fn expand_live_template_or_emmet(&mut self, ts: u64) -> Result<Option<String>, EditError> {
        if self.read_only {
            return Err(EditError::ReadOnly);
        }
        let head = self.cursors.primary().head;
        let line_idx = self.buffer.byte_to_line(head);
        let lr = self.buffer.line_byte_range(line_idx);
        let line_text = self.buffer.slice(lr.clone());
        let rel = head.saturating_sub(lr.start).min(line_text.len());
        let before = &line_text[..rel];
        let indent: String = before
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();

        // Extract word token directly before caret.
        // `+ len_utf8()`, not `+ 1`: the delimiter may be a multi-byte space (NBSP pasted from
        // a web page, U+3000), and `+ 1` would slice inside it.
        let tok_start = before
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace() || matches!(c, '(' | '{' | ';' | ','))
            .map(|(i, c)| i + c.len_utf8())
            .unwrap_or(0);
        let token = &before[tok_start..];
        if token.is_empty() {
            return Ok(None);
        }

        let engine = LiveTemplateEngine::new();
        if let Some(expanded) = engine.expand(
            self.language,
            token,
            &indent,
            &std::collections::HashMap::new(),
        ) {
            let doc_s = lr.start + tok_start;
            let doc_e = lr.start + rel;
            let caret = doc_s + self.normalized_offset(&expanded.text, expanded.cursor_offset);
            let tab_ranges: Vec<(usize, usize)> = expanded
                .tabstops
                .first()
                .map(|ts| {
                    ts.ranges
                        .iter()
                        .map(|r| {
                            (
                                self.normalized_offset(&expanded.text, r.start),
                                self.normalized_offset(&expanded.text, r.end),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            self.apply_edits(
                format!("live-template:{token}"),
                vec![TextEdit::new(doc_s, doc_e, expanded.text)],
                ts,
            )?;
            {
                let sels: Vec<Selection> = tab_ranges
                    .iter()
                    .map(|(a, b)| Selection::new(doc_s + a, doc_s + b))
                    .collect();
                if !sels.is_empty() {
                    self.cursors = CursorSet::from_selections(sels);
                    return Ok(Some(token.to_string()));
                }
            }
            self.cursors = CursorSet::new(caret);
            return Ok(Some(token.to_string()));
        }

        // Emmet expansion for HTML/JSX/Vue abbreviations (e.g. `ul>li*3`, `div.card#main`).
        if matches!(
            self.language,
            EditorLanguage::Html | EditorLanguage::TypeScript | EditorLanguage::JavaScript
        ) && looks_like_emmet(token, self.language == EditorLanguage::Html)
        {
            if let Ok(html) = expand_emmet(token) {
                let indented = html
                    .lines()
                    .enumerate()
                    .map(|(idx, l)| {
                        if idx == 0 {
                            l.to_string()
                        } else {
                            format!("{indent}{l}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let doc_s = lr.start + tok_start;
                let doc_e = lr.start + rel;
                let caret = doc_s + self.normalize_newlines(&indented).len();
                self.apply_edits("emmet", vec![TextEdit::new(doc_s, doc_e, indented)], ts)?;
                self.cursors = CursorSet::new(caret);
                return Ok(Some(format!("emmet:{token}")));
            }
        }
        Ok(None)
    }

    fn on_buffer_mutated(&mut self, first_changed_line: usize, last_changed_line: usize) {
        self.dirty = self.undo_tree.current_id() != self.saved_tx_id;
        self.content_version = self.content_version.wrapping_add(1);
        self.semantic_overlay = SemanticTokenOverlay::default();
        self.highlighter.update_incremental_range(
            &self.buffer,
            first_changed_line,
            last_changed_line,
        );
        // Cheap per keystroke: shift folds by the line delta; the O(file) recomputation runs
        // later (debounced structure refresh, or before a fold command).
        let lines = self.buffer.line_count();
        if self.line_count_cache == 0 {
            self.line_count_cache = lines;
        }
        let delta = lines as isize - self.line_count_cache as isize;
        self.folds.shift_lines(first_changed_line, delta);
        self.line_count_cache = lines;
        self.folds_stale = true;
    }

    fn refresh_derived_views(&mut self) {
        self.content_version = self.content_version.wrapping_add(1);
        self.semantic_overlay = SemanticTokenOverlay::default();
        self.highlighter.highlight_document(&self.buffer);
        self.folds
            .update_regions(compute_folds(&self.buffer.to_string(), self.language));
        self.line_count_cache = self.buffer.line_count();
        self.folds_stale = false;
    }

    /// Recomputes fold regions from the full text if edits happened since the last time.
    /// Returns `true` if it did.
    pub fn refresh_folds_if_stale(&mut self) -> bool {
        if !self.folds_stale {
            return false;
        }
        self.folds
            .update_regions(compute_folds(&self.buffer.to_string(), self.language));
        self.line_count_cache = self.buffer.line_count();
        self.folds_stale = false;
        true
    }

    /// Outline of the document. With `allow_stale` the last computed outline is returned even
    /// if the text changed since (breadcrumbs and sticky scroll are queried on every keystroke
    /// and caret move; recomputing the outline of a large file each time costs tens of ms).
    /// The structure panel asks for a fresh one after its debounce.
    fn cached_outline(&self, allow_stale: bool) -> std::sync::Arc<Vec<OutlineItem>> {
        let version = self.content_version;
        if let Some((v, outline)) = self.outline_cache.borrow().as_ref() {
            if allow_stale || *v == version {
                return std::sync::Arc::clone(outline);
            }
        }
        let outline = std::sync::Arc::new(compute_outline(&self.buffer.to_string(), self.language));
        *self.outline_cache.borrow_mut() = Some((version, std::sync::Arc::clone(&outline)));
        outline
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("glcode-doc-{name}-{nanos}"))
    }

    #[test]
    fn editor_document_full_lifecycle_edit_undo_save_reload_and_postfix() {
        let dir = temp_path("lifecycle");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("service.go");
        fs::write(
            &file,
            "package main\n\nfunc run() error {\n\titems.forr\n}\n",
        )
        .unwrap();

        let mut doc = EditorDocument::open_file(&file).unwrap();
        assert_eq!(doc.language, EditorLanguage::Go);
        assert!(!doc.is_large_file());
        assert!(!doc.dirty);

        // Place caret at end of `\titems.forr` (line 3) and expand Go postfix.
        let line3_end = doc.buffer.line_byte_range(3).end;
        doc.cursors = CursorSet::new(line3_end);
        let expanded = doc.expand_postfix_at_primary(1000).unwrap().unwrap();
        assert_eq!(expanded.template_key, "forr");
        assert!(doc.dirty);
        assert!(doc
            .buffer
            .to_string()
            .contains("for _, item := range items"));

        // Diagnostics, inlay hints, debug values, and DisplayMap integration.
        doc.diagnostics.push(EditorDiagnostic {
            start_line: 3,
            start_col: 1,
            end_line: 3,
            end_col: 10,
            severity: DiagnosticSeverity::Warning,
            message: "unused loop variable".into(),
            source: Some("gopls".into()),
            code: None,
        });
        doc.debug_values.push(InlineDebugValue {
            line: 3,
            label: "len(items) = 4".into(),
        });
        let map = doc.display_map();
        assert!(map
            .visual_line_text(&doc.buffer, 3)
            .contains("len(items) = 4"));

        // Undo returns to clean state (`dirty == false`).
        assert!(doc.undo().unwrap());
        assert!(!doc.dirty);
        assert!(doc.redo().unwrap());
        assert!(doc.dirty);

        // Save with WAL clear + LocalHistory snapshot.
        let journal = RecoveryJournal::new(&dir);
        let history = LocalHistoryStore::new(&dir);
        doc.save_with_recovery(&journal, Some(&history), "after postfix")
            .unwrap();
        assert!(!doc.dirty);
        assert_eq!(history.list_revisions(&file).unwrap().len(), 1);

        // External modification on disk -> reload_from_disk picks it up.
        fs::write(&file, "package main\n// reloaded\n").unwrap();
        doc.reload_from_disk().unwrap();
        assert_eq!(doc.buffer.to_string(), "package main\n// reloaded\n");
        assert!(!doc.dirty);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn typing_right_after_save_marks_document_dirty() {
        let dir = temp_path("dirty-after-save");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        fs::write(&file, "").unwrap();
        let mut doc = EditorDocument::open_file(&file).unwrap();
        for (i, ch) in ["a", "b", "c"].iter().enumerate() {
            doc.insert_text(ch, 1000 + i as u64 * 10).unwrap();
        }
        doc.save().unwrap();
        assert!(!doc.dirty);
        // Within the 1 s coalescing window of the previous keystroke.
        doc.insert_text("d", 1040).unwrap();
        assert!(doc.dirty, "edit after save must mark the document dirty");
        assert!(doc.undo().unwrap());
        assert_eq!(doc.buffer.to_string(), "abc");
        assert!(!doc.dirty, "undo back to the saved state is clean again");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_utf8_files_open_read_only_and_utf16_round_trips() {
        let dir = temp_path("encodings");
        fs::create_dir_all(&dir).unwrap();

        let cp1251 = dir.join("legacy.php");
        let original = b"<?php echo '\xef\xf0\xe8\xe2\xe5\xf2';\n".to_vec();
        fs::write(&cp1251, &original).unwrap();
        let mut doc = EditorDocument::open_file(&cp1251).unwrap();
        assert!(doc.decode_lossy && doc.read_only);
        assert!(doc.save().is_err());
        assert_eq!(fs::read(&cp1251).unwrap(), original);

        let utf16 = dir.join("notes.txt");
        let bytes = encode_text("строка\r\nline 2\r\n", TextEncoding::Utf16Le);
        fs::write(&utf16, &bytes).unwrap();
        let mut doc = EditorDocument::open_file(&utf16).unwrap();
        assert_eq!(doc.encoding, TextEncoding::Utf16Le);
        assert_eq!(doc.line_ending, LineEnding::CrLf);
        assert!(!doc.read_only);
        assert_eq!(doc.buffer.to_string(), "строка\r\nline 2\r\n");
        doc.dirty = true;
        doc.save().unwrap();
        assert_eq!(fs::read(&utf16).unwrap(), bytes);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn editor_document_switches_to_large_file_mode_above_threshold() {
        let path = temp_path("huge.log");
        {
            let mut f = fs::File::create(&path).unwrap();
            for i in 0..100 {
                writeln!(f, "log line number {i}").unwrap();
            }
        }

        // Set threshold to 256 bytes so the ~2 KB file triggers large-file mode.
        let mut doc = EditorDocument::open_file_with_threshold(&path, 256).unwrap();
        assert!(doc.is_large_file());
        assert!(doc.read_only);
        // A read-only preview of the beginning is shown (bounded by LARGE_FILE_PREVIEW_BYTES).
        assert!(doc.buffer.to_string().starts_with("log line number 0\n"));
        assert!(doc.buffer.len_bytes() <= LARGE_FILE_PREVIEW_BYTES);
        assert!(matches!(doc.insert_text("x", 1), Err(EditError::ReadOnly)));

        let viewer = doc.open_large_viewer().unwrap().unwrap();
        let win = viewer.read_line_window(50, 3).unwrap();
        assert_eq!(win.lines[0], "log line number 50");
        assert_eq!(win.lines.len(), 3);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn editor_document_and_dtos_roundtrip_serde_json() {
        let mut doc =
            EditorDocument::from_text("fn main() {\n    let x = 42;\n}\n", EditorLanguage::Rust);
        doc.inlay_hints.push(InlayHint {
            line: 1,
            col: 9,
            label: ": i32".into(),
            kind: InlayHintKind::Type,
        });
        let json = serde_json::to_string(&doc).unwrap();
        let decoded: EditorDocument = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.buffer.to_string(), doc.buffer.to_string());
        assert_eq!(decoded.language, EditorLanguage::Rust);
        assert_eq!(decoded.inlay_hints.len(), 1);
    }

    #[test]
    fn php_reformat_and_multiline_edits_keep_syntax_highlighting_exact() {
        let before = "<?php\nclass UserService {\npublic function find(int $id): ?string {\n$name = 'Alice';\nreturn $name;\n}\n}\n";
        let after = "<?php\nclass UserService {\n    public function find(int $id): ?string {\n        $name = 'Alice';\n        return $name;\n    }\n}\n";
        assert_eq!(before.lines().count(), after.lines().count());

        let mut doc = EditorDocument::from_text(before, EditorLanguage::Php);
        let old_len = doc.buffer.len_bytes();
        doc.apply_edits("Reformat Code", vec![TextEdit::new(0, old_len, after)], 100)
            .unwrap();

        let fresh = EditorDocument::from_text(after, EditorLanguage::Php);
        assert_eq!(doc.buffer.line_count(), fresh.buffer.line_count());
        for line_idx in 0..fresh.buffer.line_count() {
            assert_eq!(
                doc.highlight_line(line_idx),
                fresh.highlight_line(line_idx),
                "stale highlight spans on line {line_idx}"
            );
        }

        // Multi-cursor edit on distant lines (lines 2 and 4) must re-highlight both lines.
        let l2 = doc.buffer.line_to_byte(2);
        let l4 = doc.buffer.line_to_byte(4);
        doc.cursors = CursorSet::from_selections(vec![Selection::caret(l2), Selection::caret(l4)]);
        doc.insert_text("// ", 200).unwrap();
        let fresh_mc = EditorDocument::from_text(&doc.buffer.to_string(), EditorLanguage::Php);
        for line_idx in 0..fresh_mc.buffer.line_count() {
            assert_eq!(
                doc.highlight_line(line_idx),
                fresh_mc.highlight_line(line_idx),
                "stale highlight spans after multi-cursor edit on line {line_idx}"
            );
        }
    }
}

#[cfg(test)]
mod crlf_editing_tests {
    use super::*;

    #[test]
    fn crlf_documents_stay_crlf_and_caret_never_splits_a_line_break() {
        let mut doc = EditorDocument::from_text("a\r\nb\r\n", EditorLanguage::PlainText);
        assert_eq!(doc.line_ending, LineEnding::CrLf);
        doc.cursors = CursorSet::new(1);
        doc.insert_text("\nX", 1).unwrap();
        assert_eq!(doc.buffer.to_string(), "a\r\nX\r\nb\r\n");
        // Right arrow from before `\r\n` jumps over the whole pair.
        assert_eq!(doc.buffer.next_char_boundary(1), 3);
        assert_eq!(doc.buffer.prev_char_boundary(3), 1);
        // Backspace after a line break removes both bytes.
        doc.cursors = CursorSet::new(3);
        doc.delete_backward(10_000).unwrap();
        assert_eq!(doc.buffer.to_string(), "aX\r\nb\r\n");
        assert_eq!(doc.normalized_offset("x\ny\nz", 4), 6);
    }

    #[test]
    fn emmet_only_triggers_on_markup_abbreviations() {
        assert!(!looks_like_emmet("x*2", false));
        assert!(!looks_like_emmet("count>0", false));
        assert!(looks_like_emmet("ul>li*3", false));
        assert!(looks_like_emmet("div", true));
        assert!(!looks_like_emmet("div", false));
        assert!(looks_like_emmet(".card", true));
        assert!(!looks_like_emmet("foo.bar", true));
    }
}

#[cfg(test)]
mod whitespace_cleanup_tests {
    use super::*;

    #[test]
    fn cleanup_trims_line_ends_and_adds_a_final_line_break() {
        let mut doc = EditorDocument::from_text("a  \r\n\t\r\nb \t\r\nc  ", EditorLanguage::Go);
        doc.cursors = CursorSet::new(doc.buffer.line_byte_range(2).end);
        assert!(doc.clean_up_whitespace(true, true, 1).unwrap());
        // The caret line keeps its whitespace; the last line also gets the document's break.
        assert_eq!(doc.buffer.to_string(), "a\r\n\r\nb \t\r\nc\r\n");
        assert_eq!(
            doc.buffer.byte_to_line_col(doc.cursors.primary().head),
            (2, 3)
        );
        assert!(!doc.clean_up_whitespace(true, true, 2).unwrap());
        doc.undo().unwrap();
        assert_eq!(doc.buffer.to_string(), "a  \r\n\t\r\nb \t\r\nc  ");

        // A caret at the end of the text stays on its line.
        let mut doc = EditorDocument::from_text("x", EditorLanguage::Go);
        doc.cursors = CursorSet::new(1);
        assert!(doc.clean_up_whitespace(false, true, 1).unwrap());
        assert_eq!(doc.buffer.to_string(), "x\n");
        assert_eq!(doc.cursors.primary().head, 1);
        doc.undo().unwrap();
        doc.redo().unwrap();
        assert_eq!(doc.cursors.primary().head, 1);

        // Markdown keeps trailing spaces (a line break) and an empty file stays empty.
        let mut doc = EditorDocument::from_text("a  \nb", EditorLanguage::Markdown);
        doc.cursors = CursorSet::new(0);
        assert!(doc.clean_up_whitespace(true, true, 1).unwrap());
        assert_eq!(doc.buffer.to_string(), "a  \nb\n");
        let mut doc = EditorDocument::from_text("", EditorLanguage::Go);
        assert!(!doc.clean_up_whitespace(true, true, 1).unwrap());
    }
}

#[cfg(test)]
mod delete_forward_tests {
    use super::*;

    fn doc_with(text: &str, sels: Vec<Selection>) -> EditorDocument {
        let mut doc = EditorDocument::from_text(text, EditorLanguage::PlainText);
        doc.cursors = CursorSet::from_selections(sels);
        doc
    }

    #[test]
    fn delete_forward_acts_on_every_cursor() {
        // Carets before `b` and `e`; the second sits on a multibyte character.
        let mut doc = doc_with("abc\nдеж", vec![Selection::caret(1), Selection::caret(6)]);
        doc.delete_forward(1).unwrap();
        assert_eq!(doc.buffer.to_string(), "ac\nдж");
        let carets: Vec<usize> = doc.cursors.selections().iter().map(|s| s.head).collect();
        assert_eq!(carets, vec![1, 5]);
    }

    #[test]
    fn caret_at_the_end_deletes_nothing_while_others_still_delete() {
        // The old "move right, then backspace" removed `c` for the caret at the end.
        let mut doc = doc_with("abc", vec![Selection::caret(0), Selection::caret(3)]);
        doc.delete_forward(1).unwrap();
        assert_eq!(doc.buffer.to_string(), "bc");
    }

    #[test]
    fn selections_are_deleted_and_crlf_goes_as_a_pair() {
        let mut doc = doc_with(
            "one\r\ntwo three",
            vec![Selection::caret(3), Selection::new(9, 14)],
        );
        doc.delete_forward(1).unwrap();
        assert_eq!(doc.buffer.to_string(), "onetwo ");
    }
}
