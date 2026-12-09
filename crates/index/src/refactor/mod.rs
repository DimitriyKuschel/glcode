//! Reference updates for "rename / move file or directory" refactorings: computes the text
//! edits that keep imports, module declarations and namespaces valid after entries move.
//!
//! Coverage (textual, resolution-aware; every edit is previewed before it is applied):
//! - TypeScript / JavaScript (+ Vue/Svelte): relative specifiers, `tsconfig`/`jsconfig` path
//!   aliases and `baseUrl`, `.js`-extension ESM style, directory `index` imports; the moved
//!   file's own relative imports are re-based.
//! - CSS / SCSS / Less / HTML / Markdown: relative `@import`, `url()`, `src`/`href`, links.
//! - Go: import paths of moved package directories (module path from `go.mod`).
//! - Python: absolute and relative `import` / `from … import`, plus module-name usages.
//! - Rust: renamed modules — `mod` declarations, `crate::`, `super::`, `self::`, `crate_name::`.
//! - PHP: PSR-4 classes (`namespace`, declaration, `use`, qualified names, short-name usages)
//!   and `require __DIR__ . '/…'` paths.

mod boolean_operand;
pub mod code_actions;
#[cfg(test)]
mod code_actions_tests;
mod go;
pub mod imports;
mod js;
mod php;
mod python;
mod rust_lang;
#[cfg(test)]
mod tests;

pub use code_actions::{
    available_refactorings, count_expression_occurrences, find_code_ident_occurrences,
    find_enclosing_function, identifier_at, parse_signature_at, plan_change_signature,
    plan_copy_file_or_class, plan_encapsulate_field, plan_extract_constant, plan_extract_field,
    plan_extract_interface, plan_extract_method, plan_extract_parameter, plan_extract_variable,
    plan_inline_symbol, plan_introduce_parameter_object, plan_invert_boolean, plan_move_symbol,
    plan_pull_members_up, plan_push_members_down, plan_quick_refactor, plan_rename_symbol,
    plan_safe_delete_files, plan_safe_delete_symbol, plan_unwrap_statement,
    resolve_expression_span, ChangeSignatureSpec, ConflictSeverity, CreatedFile, ParsedSignature,
    RefactorActionId, RefactorConflict, RefactorItem, RefactorPlan, SignatureParam,
};
pub use imports::{
    build_code_mask, format_code_builtin, format_code_edit, optimize_imports_edit,
    optimize_imports_text,
};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::metadata::GoModuleInfo;

/// What kind of reference an edit updates (shown in the preview).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReferenceKind {
    Import,
    ModuleDecl,
    Namespace,
    Declaration,
    Usage,
    Path,
}

/// One text replacement. `start..end` are byte offsets into the file's current content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceEdit {
    /// File to edit, workspace-relative path **after** the move.
    pub rel_path: String,
    pub start: usize,
    pub end: usize,
    pub old_text: String,
    pub new_text: String,
    /// 1-based line of `start`.
    pub line: u32,
    /// Byte offset of `start` within its line.
    pub column: usize,
    pub line_text: String,
    pub kind: ReferenceKind,
}

/// Situations the planner detected but deliberately does not rewrite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanNote {
    /// A Rust module moved to another directory (`mod` declarations must be moved by hand).
    RustModuleMoved(String),
    /// A Rust module has a companion file/directory that should be renamed as well.
    RustCompanion(String),
    /// A Go file moved into another package directory.
    GoFileMovedBetweenPackages(String),
    /// A Python `from pkg import a, b` mixes moved and unmoved names.
    PythonMultiNameImport(String),
    /// A PHP class changed namespace; its own references to the old namespace need review.
    PhpNamespaceChanged(String),
    /// Java/Kotlin package declarations are not rewritten.
    JvmPackageNotUpdated(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovePlan {
    pub edits: Vec<ReferenceEdit>,
    pub notes: Vec<PlanNote>,
}

impl MovePlan {
    pub fn files_affected(&self) -> usize {
        self.edits
            .iter()
            .map(|e| e.rel_path.as_str())
            .collect::<HashSet<_>>()
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.edits.is_empty() && self.notes.is_empty()
    }
}

/// A rename or move of one workspace entry (workspace-relative paths, `/` separators).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathMove {
    pub old: String,
    pub new: String,
    pub is_dir: bool,
}

/// Read-only view of the project **before** the move.
pub struct ProjectSnapshot<'a> {
    /// All text files of the workspace.
    pub files: &'a [String],
    /// Current content of a file (open editor buffers take precedence over disk).
    pub read: &'a dyn Fn(&str) -> Option<String>,
    pub go_modules: &'a [GoModuleInfo],
}

/// Computes all reference edits needed for `moves` (planned before touching the disk).
pub fn plan_reference_updates(snapshot: &ProjectSnapshot<'_>, moves: &[PathMove]) -> MovePlan {
    let moves: Vec<PathMove> = moves
        .iter()
        .filter(|m| !m.old.is_empty() && !m.new.is_empty() && m.old != m.new)
        .cloned()
        .collect();
    if moves.is_empty() {
        return MovePlan::default();
    }
    let mut ctx = Ctx::new(snapshot, &moves);
    js::plan_js(&mut ctx);
    js::plan_web(&mut ctx);
    go::plan_go(&mut ctx, &moves);
    python::plan_python(&mut ctx, &moves);
    rust_lang::plan_rust(&mut ctx, &moves);
    php::plan_php(&mut ctx, &moves);
    for m in &moves {
        let jvm = matches!(ext_of(&m.old), "java" | "kt")
            || (m.is_dir && ctx.has_files_with_ext_under(&m.old, &["java", "kt"]));
        if jvm && dir_of(&m.old) != dir_of(&m.new) {
            ctx.note(PlanNote::JvmPackageNotUpdated(m.new.clone()));
        }
    }
    let notes = std::mem::take(&mut ctx.notes);
    MovePlan {
        edits: ctx.out.finish(),
        notes,
    }
}

// ----------------------------------------------------------------------------------------
// Path helpers
// ----------------------------------------------------------------------------------------

pub(crate) fn file_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

pub(crate) fn dir_of(p: &str) -> &str {
    p.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

pub(crate) fn ext_of(p: &str) -> &str {
    file_name(p).rsplit_once('.').map(|(_, e)| e).unwrap_or("")
}

pub(crate) fn stem_of(p: &str) -> &str {
    let name = file_name(p);
    match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => name,
    }
}

pub(crate) fn join(dir: &str, rel: &str) -> String {
    if dir.is_empty() {
        rel.to_string()
    } else if rel.is_empty() {
        dir.to_string()
    } else {
        format!("{dir}/{rel}")
    }
}

/// Resolves `.` and `..` segments; `None` if the path escapes the workspace root.
pub(crate) fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

/// `path` relative to directory `dir` (`Some("")` when equal).
pub(crate) fn strip_dir<'p>(path: &'p str, dir: &str) -> Option<&'p str> {
    if dir.is_empty() {
        return Some(path);
    }
    if path == dir {
        return Some("");
    }
    path.strip_prefix(dir)?.strip_prefix('/')
}

/// Relative module specifier from directory `from_dir` to `to` (`./x`, `../a/x`, `.`).
pub(crate) fn relative_spec(from_dir: &str, to: &str) -> String {
    let f: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let t: Vec<&str> = to.split('/').filter(|s| !s.is_empty()).collect();
    let common = f.iter().zip(t.iter()).take_while(|(a, b)| a == b).count();
    let ups = f.len() - common;
    let mut out = if ups == 0 {
        ".".to_string()
    } else {
        vec![".."; ups].join("/")
    };
    let rest = t[common..].join("/");
    if !rest.is_empty() {
        out.push('/');
        out.push_str(&rest);
    }
    out
}

pub(crate) fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Start offsets of whole-word occurrences of `needle` (word = `[A-Za-z0-9_]`).
pub(crate) fn word_occurrences(content: &str, needle: &str) -> Vec<usize> {
    let bytes = content.as_bytes();
    content
        .match_indices(needle)
        .map(|(i, _)| i)
        .filter(|&i| {
            let before_ok = i == 0 || !is_word_byte(bytes[i - 1]);
            let end = i + needle.len();
            let after_ok = end >= bytes.len() || !is_word_byte(bytes[end]);
            before_ok && after_ok
        })
        .collect()
}

// ----------------------------------------------------------------------------------------
// Planning context
// ----------------------------------------------------------------------------------------

/// Maps pre-move paths to post-move paths.
pub(crate) struct Mapper<'m> {
    moves: &'m [PathMove],
}

impl Mapper<'_> {
    /// New path of `p` if it is (or lives inside) a moved entry.
    pub fn moved(&self, p: &str) -> Option<String> {
        for m in self.moves {
            if p == m.old {
                return Some(m.new.clone());
            }
            if m.is_dir {
                if let Some(rest) = strip_dir(p, &m.old).filter(|r| !r.is_empty()) {
                    return Some(join(&m.new, rest));
                }
            }
        }
        None
    }

    pub fn map(&self, p: &str) -> String {
        self.moved(p).unwrap_or_else(|| p.to_string())
    }
}

struct RawEdit {
    start: usize,
    end: usize,
    new_text: String,
    kind: ReferenceKind,
}

#[derive(Default)]
pub(crate) struct Collector {
    files: BTreeMap<String, (Rc<String>, Vec<RawEdit>)>,
}

impl Collector {
    pub fn push(
        &mut self,
        new_path: &str,
        content: &Rc<String>,
        start: usize,
        end: usize,
        new_text: String,
        kind: ReferenceKind,
    ) {
        if end > content.len() || start > end || content.get(start..end) == Some(new_text.as_str())
        {
            return;
        }
        let entry = self
            .files
            .entry(new_path.to_string())
            .or_insert_with(|| (Rc::clone(content), Vec::new()));
        entry.1.push(RawEdit {
            start,
            end,
            new_text,
            kind,
        });
    }

    /// Sorted, de-duplicated, non-overlapping edits with line information.
    pub fn finish(self) -> Vec<ReferenceEdit> {
        let mut out = Vec::new();
        for (path, (content, mut edits)) in self.files {
            edits.sort_by_key(|e| (e.start, e.end));
            let mut prev: Option<(usize, usize)> = None;
            for e in edits {
                if let Some((ps, pe)) = prev {
                    if e.start < pe || (e.start == ps && e.end == pe) {
                        continue;
                    }
                }
                prev = Some((e.start, e.end));
                let line_start = content[..e.start].rfind('\n').map(|i| i + 1).unwrap_or(0);
                let line_end = content[e.start..]
                    .find('\n')
                    .map(|i| e.start + i)
                    .unwrap_or(content.len());
                out.push(ReferenceEdit {
                    rel_path: path.clone(),
                    start: e.start,
                    end: e.end,
                    old_text: content[e.start..e.end].to_string(),
                    new_text: e.new_text,
                    line: content[..e.start].matches('\n').count() as u32 + 1,
                    column: e.start - line_start,
                    line_text: content[line_start..line_end]
                        .trim_end_matches('\r')
                        .to_string(),
                    kind: e.kind,
                });
            }
        }
        out
    }
}

pub(crate) struct Ctx<'s> {
    pub snapshot: &'s ProjectSnapshot<'s>,
    pub files: HashSet<&'s str>,
    pub dirs: HashSet<String>,
    pub mapper: Mapper<'s>,
    cache: HashMap<String, Option<Rc<String>>>,
    pub out: Collector,
    pub notes: Vec<PlanNote>,
}

impl<'s> Ctx<'s> {
    fn new(snapshot: &'s ProjectSnapshot<'s>, moves: &'s [PathMove]) -> Self {
        let files: HashSet<&str> = snapshot.files.iter().map(String::as_str).collect();
        let mut dirs = HashSet::new();
        for f in snapshot.files {
            let mut d = dir_of(f);
            while !d.is_empty() && dirs.insert(d.to_string()) {
                d = dir_of(d);
            }
        }
        Self {
            snapshot,
            files,
            dirs,
            mapper: Mapper { moves },
            cache: HashMap::new(),
            out: Collector::default(),
            notes: Vec::new(),
        }
    }

    pub fn content(&mut self, path: &str) -> Option<Rc<String>> {
        if let Some(c) = self.cache.get(path) {
            return c.clone();
        }
        let c = (self.snapshot.read)(path).map(Rc::new);
        self.cache.insert(path.to_string(), c.clone());
        c
    }

    pub fn has(&self, p: &str) -> bool {
        self.files.contains(p)
    }

    pub fn is_dir(&self, p: &str) -> bool {
        self.dirs.contains(p)
    }

    pub fn files_with_ext(&self, exts: &[&str]) -> Vec<String> {
        self.snapshot
            .files
            .iter()
            .filter(|p| exts.contains(&ext_of(p)))
            .cloned()
            .collect()
    }

    pub fn has_files_with_ext_under(&self, dir: &str, exts: &[&str]) -> bool {
        self.snapshot
            .files
            .iter()
            .any(|f| exts.contains(&ext_of(f)) && strip_dir(f, dir).is_some_and(|r| !r.is_empty()))
    }

    /// (old, new) paths of every file affected by the moves.
    pub fn moved_files(&self) -> Vec<(String, String)> {
        self.snapshot
            .files
            .iter()
            .filter_map(|f| self.mapper.moved(f).map(|n| (f.clone(), n)))
            .collect()
    }

    pub fn note(&mut self, n: PlanNote) {
        if !self.notes.contains(&n) {
            self.notes.push(n);
        }
    }
}
