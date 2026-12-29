//! Code folding, file outline/structure, breadcrumbs, sticky scroll headers,
//! indent guides, and visual coordinate `DisplayMap`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::highlight::EditorLanguage;
use crate::rope::RopeBuffer;

/// Classification of a foldable code range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FoldKind {
    Block,
    Indentation,
    Comment,
    Imports,
    Region,
}

/// Foldable range of 0-based inclusive buffer lines (`start_line < end_line`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldRange {
    pub start_line: usize,
    pub end_line: usize,
    pub kind: FoldKind,
    pub placeholder: String,
}

/// Computes foldable regions for `text` in `language` (brace, indentation, comment,
/// import-group, region-marker, HTML-tag, and Markdown-heading folds).
pub fn compute_folds(text: &str, language: EditorLanguage) -> Vec<FoldRange> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() < 2 {
        return Vec::new();
    }

    let mut folds = Vec::new();

    // Universal `#region` / `// region` .. `#endregion` / `// endregion` markers.
    collect_region_folds(&lines, &mut folds);

    match language {
        EditorLanguage::Python | EditorLanguage::Yaml => {
            collect_indentation_folds(&lines, &mut folds);
        }
        EditorLanguage::Markdown => {
            collect_markdown_folds(&lines, &mut folds);
        }
        EditorLanguage::Html => {
            collect_html_folds(&lines, &mut folds);
        }
        EditorLanguage::Go
        | EditorLanguage::Rust
        | EditorLanguage::TypeScript
        | EditorLanguage::JavaScript
        | EditorLanguage::Php
        | EditorLanguage::Java
        | EditorLanguage::Css
        | EditorLanguage::Json => {
            collect_brace_and_comment_folds(&lines, &mut folds);
            collect_import_folds(&lines, language, &mut folds);
        }
        _ => {
            collect_indentation_folds(&lines, &mut folds);
        }
    }

    // Deduplicate by start_line keeping the widest range, then sort ascending.
    let mut by_start: BTreeMap<usize, FoldRange> = BTreeMap::new();
    for f in folds {
        if f.start_line >= f.end_line {
            continue;
        }
        by_start
            .entry(f.start_line)
            .and_modify(|existing| {
                if f.end_line > existing.end_line {
                    *existing = f.clone();
                }
            })
            .or_insert(f);
    }

    by_start.into_values().collect()
}

fn collect_region_folds(lines: &[&str], out: &mut Vec<FoldRange>) {
    let mut stack: Vec<(usize, String)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let lower = line.trim().to_ascii_lowercase();
        if lower.starts_with("// region")
            || lower.starts_with("//#region")
            || lower.starts_with("// #region")
            || lower.starts_with("#region")
            || lower.starts_with("# region")
        {
            let label = line.trim().to_string();
            stack.push((idx, label));
        } else if lower.starts_with("// endregion")
            || lower.starts_with("//#endregion")
            || lower.starts_with("// #endregion")
            || lower.starts_with("#endregion")
            || lower.starts_with("# endregion")
        {
            if let Some((start, label)) = stack.pop() {
                if idx > start {
                    out.push(FoldRange {
                        start_line: start,
                        end_line: idx,
                        kind: FoldKind::Region,
                        placeholder: format!("{label} ..."),
                    });
                }
            }
        }
    }
}

fn collect_brace_and_comment_folds(lines: &[&str], out: &mut Vec<FoldRange>) {
    let mut brace_stack: Vec<(char, usize)> = Vec::new();
    let mut block_comment_start: Option<usize> = None;

    for (line_idx, line) in lines.iter().enumerate() {
        let bytes = line.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;
        let mut in_string: Option<u8> = None;

        while i < len {
            if block_comment_start.is_some() {
                if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    if let Some(start) = block_comment_start.take() {
                        if line_idx > start {
                            out.push(FoldRange {
                                start_line: start,
                                end_line: line_idx,
                                kind: FoldKind::Comment,
                                placeholder: "/* ... */".to_string(),
                            });
                        }
                    }
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }

            if let Some(q) = in_string {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                } else if bytes[i] == q {
                    in_string = None;
                    i += 1;
                } else {
                    i += 1;
                }
                continue;
            }

            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                break;
            }
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_comment_start = Some(line_idx);
                i += 2;
                continue;
            }
            match bytes[i] {
                b'"' | b'\'' | b'`' => {
                    in_string = Some(bytes[i]);
                }
                b'{' => brace_stack.push(('{', line_idx)),
                b'[' => brace_stack.push(('[', line_idx)),
                b'}' => {
                    if let Some(pos) = brace_stack.iter().rposition(|(ch, _)| *ch == '{') {
                        let (_, start) = brace_stack.remove(pos);
                        if line_idx > start {
                            out.push(FoldRange {
                                start_line: start,
                                end_line: line_idx,
                                kind: FoldKind::Block,
                                placeholder: "{ ... }".to_string(),
                            });
                        }
                    }
                }
                b']' => {
                    if let Some(pos) = brace_stack.iter().rposition(|(ch, _)| *ch == '[') {
                        let (_, start) = brace_stack.remove(pos);
                        if line_idx > start {
                            out.push(FoldRange {
                                start_line: start,
                                end_line: line_idx,
                                kind: FoldKind::Block,
                                placeholder: "[ ... ]".to_string(),
                            });
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

fn collect_import_folds(lines: &[&str], language: EditorLanguage, out: &mut Vec<FoldRange>) {
    let is_import_line = |l: &str| -> bool {
        let t = l.trim();
        match language {
            EditorLanguage::Rust => t.starts_with("use "),
            EditorLanguage::TypeScript | EditorLanguage::JavaScript | EditorLanguage::Java => {
                t.starts_with("import ")
            }
            EditorLanguage::Php => t.starts_with("use "),
            EditorLanguage::Go => t.starts_with("import "),
            _ => false,
        }
    };

    let mut run_start: Option<usize> = None;
    let mut run_end = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        if is_import_line(line) {
            if run_start.is_none() {
                run_start = Some(idx);
            }
            run_end = idx;
        } else if !line.trim().is_empty() {
            if let Some(s) = run_start.take() {
                if run_end > s {
                    out.push(FoldRange {
                        start_line: s,
                        end_line: run_end,
                        kind: FoldKind::Imports,
                        placeholder: "imports ...".to_string(),
                    });
                }
            }
        }
    }
    if let Some(s) = run_start {
        if run_end > s {
            out.push(FoldRange {
                start_line: s,
                end_line: run_end,
                kind: FoldKind::Imports,
                placeholder: "imports ...".to_string(),
            });
        }
    }
}

fn collect_indentation_folds(lines: &[&str], out: &mut Vec<FoldRange>) {
    let indents: Vec<Option<usize>> = lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                None
            } else {
                Some(visual_indent(l, 4))
            }
        })
        .collect();

    for i in 0..lines.len() {
        let Some(base_indent) = indents[i] else {
            continue;
        };
        let mut last_body_line = i;
        for (j, indent_opt) in indents.iter().enumerate().skip(i + 1) {
            match indent_opt {
                None => continue,
                Some(ind) if *ind > base_indent => {
                    last_body_line = j;
                }
                Some(_) => break,
            }
        }
        if last_body_line > i {
            out.push(FoldRange {
                start_line: i,
                end_line: last_body_line,
                kind: FoldKind::Indentation,
                placeholder: "...".to_string(),
            });
        }
    }
}

fn collect_markdown_folds(lines: &[&str], out: &mut Vec<FoldRange>) {
    let mut headings: Vec<(usize, usize)> = Vec::new(); // (line, level)
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim_start();
        if t.starts_with('#') {
            let level = t.bytes().take_while(|&b| b == b'#').count();
            if level <= 6 && t.as_bytes().get(level).is_some_and(|&b| b == b' ') {
                headings.push((idx, level));
            }
        }
    }
    for (pos, &(start, level)) in headings.iter().enumerate() {
        let mut end = lines.len().saturating_sub(1);
        for &(next_line, next_level) in &headings[pos + 1..] {
            if next_level <= level {
                end = next_line.saturating_sub(1);
                break;
            }
        }
        while end > start && lines[end].trim().is_empty() {
            end -= 1;
        }
        if end > start {
            out.push(FoldRange {
                start_line: start,
                end_line: end,
                kind: FoldKind::Block,
                placeholder: "...".to_string(),
            });
        }
    }
}

fn collect_html_folds(lines: &[&str], out: &mut Vec<FoldRange>) {
    let mut stack: Vec<(String, usize)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("</") {
            let tag: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
                .collect();
            if let Some(pos) = stack
                .iter()
                .rposition(|(name, _)| name.eq_ignore_ascii_case(&tag))
            {
                let (name, start) = stack.remove(pos);
                if idx > start {
                    out.push(FoldRange {
                        start_line: start,
                        end_line: idx,
                        kind: FoldKind::Block,
                        placeholder: format!("<{name}>...</{name}>"),
                    });
                }
            }
        } else if t.starts_with('<') && !t.starts_with("<!") && !t.ends_with("/>") {
            let tag: String = t[1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == ':')
                .collect();
            if !tag.is_empty() && !t.contains(&format!("</{tag}>")) {
                stack.push((tag, idx));
            }
        }
    }
}

/// Stateful code-folding tracker controlling which foldable regions are collapsed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldState {
    regions: Vec<FoldRange>,
    collapsed: BTreeSet<usize>,
}

impl FoldState {
    pub fn new(mut regions: Vec<FoldRange>) -> Self {
        sort_regions(&mut regions);
        Self {
            regions,
            collapsed: BTreeSet::new(),
        }
    }

    pub fn from_text(text: &str, language: EditorLanguage) -> Self {
        Self::new(compute_folds(text, language))
    }

    pub fn regions(&self) -> &[FoldRange] {
        &self.regions
    }

    /// Replaces available fold regions while keeping currently collapsed start lines that still exist.
    pub fn update_regions(&mut self, mut regions: Vec<FoldRange>) {
        sort_regions(&mut regions);
        let valid_starts: BTreeSet<usize> = regions.iter().map(|r| r.start_line).collect();
        self.collapsed.retain(|line| valid_starts.contains(line));
        self.regions = regions;
    }

    /// Moves folds (and collapsed state) below an edit by `delta` lines.
    ///
    /// `edit_line` is the first changed line; a fold starting after it moves, one that encloses
    /// it grows/shrinks. This keeps collapsed folds attached to the same code between full
    /// recomputations (pressing Enter above a collapsed function must not unfold it or
    /// collapse an unrelated region).
    pub fn shift_lines(&mut self, edit_line: usize, delta: isize) {
        if delta == 0 {
            return;
        }
        let shift = |line: usize| -> usize { (line as isize + delta).max(0) as usize };
        for r in &mut self.regions {
            if r.start_line > edit_line {
                r.start_line = shift(r.start_line);
                r.end_line = shift(r.end_line);
            } else if r.end_line >= edit_line {
                r.end_line = shift(r.end_line).max(r.start_line);
            }
        }
        self.regions.retain(|r| r.end_line > r.start_line);
        self.collapsed = self
            .collapsed
            .iter()
            .map(|&l| if l > edit_line { shift(l) } else { l })
            .collect();
        sort_regions(&mut self.regions);
    }

    pub fn fold_starting_at(&self, start_line: usize) -> Option<&FoldRange> {
        let idx = self.regions.partition_point(|r| r.start_line < start_line);
        self.regions.get(idx).filter(|r| r.start_line == start_line)
    }

    /// Toggles the fold starting at `start_line`. Returns `true` if now collapsed.
    pub fn toggle(&mut self, start_line: usize) -> bool {
        if self.fold_starting_at(start_line).is_none() {
            return false;
        }
        if self.collapsed.contains(&start_line) {
            self.collapsed.remove(&start_line);
            false
        } else {
            self.collapsed.insert(start_line);
            true
        }
    }

    pub fn fold(&mut self, start_line: usize) -> bool {
        if self.fold_starting_at(start_line).is_some() {
            self.collapsed.insert(start_line);
            true
        } else {
            false
        }
    }

    pub fn unfold(&mut self, start_line: usize) -> bool {
        self.collapsed.remove(&start_line)
    }

    pub fn fold_all(&mut self) {
        for r in &self.regions {
            self.collapsed.insert(r.start_line);
        }
    }

    pub fn unfold_all(&mut self) {
        self.collapsed.clear();
    }

    pub fn is_folded(&self, start_line: usize) -> bool {
        self.collapsed.contains(&start_line)
    }

    /// Returns `true` if `line` is hidden inside any currently collapsed fold range.
    pub fn is_line_hidden(&self, line: usize) -> bool {
        self.enclosing_collapsed_fold(line).is_some()
    }

    /// Returns the outermost collapsed fold that hides `line` (i.e. `r.start_line < line <= r.end_line`).
    ///
    /// Called for every visible line on every frame: only collapsed folds are inspected (none
    /// in the common case), each found by binary search.
    pub fn enclosing_collapsed_fold(&self, line: usize) -> Option<&FoldRange> {
        self.collapsed
            .range(..line)
            .filter_map(|&start| self.fold_starting_at(start))
            .find(|r| line <= r.end_line)
    }

    /// Start lines of the collapsed folds, in order.
    pub fn collapsed_starts(&self) -> impl Iterator<Item = usize> + '_ {
        self.collapsed.iter().copied()
    }

    /// `true` when no fold is collapsed (lets callers skip per-line fold mapping).
    pub fn has_collapsed(&self) -> bool {
        !self.collapsed.is_empty()
    }
}

/// Regions ordered by start line (outer before inner for equal starts).
fn sort_regions(regions: &mut [FoldRange]) {
    regions.sort_by(|a, b| {
        a.start_line
            .cmp(&b.start_line)
            .then(b.end_line.cmp(&a.end_line))
    });
}

/// Kind of structural symbol in a file's outline tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OutlineKind {
    Module,
    Class,
    Struct,
    Interface,
    Trait,
    Enum,
    Impl,
    Function,
    Method,
    Const,
    Heading,
    Section,
}

/// Hierarchical symbol item in a file's Structure / Outline panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineItem {
    pub name: String,
    pub kind: OutlineKind,
    pub start_line: usize,
    pub end_line: usize,
    pub detail: Option<String>,
    #[serde(default)]
    pub children: Vec<OutlineItem>,
}

/// Extracts a hierarchical outline of symbols/sections for `text` in `language`.
pub fn compute_outline(text: &str, language: EditorLanguage) -> Vec<OutlineItem> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    match language {
        EditorLanguage::Markdown => compute_markdown_outline(&lines),
        EditorLanguage::Toml => compute_toml_outline(&lines),
        EditorLanguage::Python => compute_python_outline(&lines),
        _ => compute_brace_outline(&lines, language),
    }
}

fn compute_markdown_outline(lines: &[&str]) -> Vec<OutlineItem> {
    let mut flat: Vec<(usize, OutlineItem)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.starts_with('#') {
            let level = t.bytes().take_while(|&b| b == b'#').count();
            if level <= 6 && t.as_bytes().get(level) == Some(&b' ') {
                let name = t[level..].trim().to_string();
                flat.push((
                    level,
                    OutlineItem {
                        name,
                        kind: OutlineKind::Heading,
                        start_line: idx,
                        end_line: lines.len() - 1,
                        detail: Some(format!("H{level}")),
                        children: Vec::new(),
                    },
                ));
            }
        }
    }
    // Compute end lines based on next heading of equal or higher level.
    for i in 0..flat.len() {
        let lvl = flat[i].0;
        for j in (i + 1)..flat.len() {
            if flat[j].0 <= lvl {
                flat[i].1.end_line = flat[j].1.start_line.saturating_sub(1);
                break;
            }
        }
    }
    nest_by_level(flat)
}

fn compute_toml_outline(lines: &[&str]) -> Vec<OutlineItem> {
    let mut items = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            let name = t.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            items.push(OutlineItem {
                name,
                kind: OutlineKind::Section,
                start_line: idx,
                end_line: lines.len() - 1,
                detail: None,
                children: Vec::new(),
            });
        }
    }
    for i in 0..items.len().saturating_sub(1) {
        items[i].end_line = items[i + 1].start_line.saturating_sub(1);
    }
    items
}

fn compute_python_outline(lines: &[&str]) -> Vec<OutlineItem> {
    let mut flat: Vec<(usize, OutlineItem)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = visual_indent(line, 4);
        let parsed = if let Some(rest) = trimmed.strip_prefix("class ") {
            extract_ident(rest).map(|n| (n, OutlineKind::Class))
        } else if let Some(rest) = trimmed
            .strip_prefix("async def ")
            .or_else(|| trimmed.strip_prefix("def "))
        {
            extract_ident(rest).map(|n| {
                let kind = if indent > 0 {
                    OutlineKind::Method
                } else {
                    OutlineKind::Function
                };
                (n, kind)
            })
        } else {
            None
        };

        if let Some((name, kind)) = parsed {
            let mut end_line = idx;
            for (j, next) in lines.iter().enumerate().skip(idx + 1) {
                if next.trim().is_empty() {
                    continue;
                }
                if visual_indent(next, 4) > indent {
                    end_line = j;
                } else {
                    break;
                }
            }
            flat.push((
                indent,
                OutlineItem {
                    name,
                    kind,
                    start_line: idx,
                    end_line,
                    detail: None,
                    children: Vec::new(),
                },
            ));
        }
    }
    nest_by_range(flat.into_iter().map(|(_, item)| item).collect())
}

fn compute_brace_outline(lines: &[&str], language: EditorLanguage) -> Vec<OutlineItem> {
    let folds = compute_folds(&lines.join("\n"), language);
    let fold_end_by_start: BTreeMap<usize, usize> =
        folds.iter().map(|f| (f.start_line, f.end_line)).collect();

    let mut raw_items = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') {
            continue;
        }
        if let Some((name, kind, detail)) = parse_outline_header(t, language) {
            let end_line = fold_end_by_start.get(&idx).copied().unwrap_or(idx);
            raw_items.push(OutlineItem {
                name,
                kind,
                start_line: idx,
                end_line,
                detail,
                children: Vec::new(),
            });
        }
    }

    nest_by_range(raw_items)
}

fn parse_outline_header(
    trimmed: &str,
    language: EditorLanguage,
) -> Option<(String, OutlineKind, Option<String>)> {
    match language {
        EditorLanguage::Go => {
            if let Some(rest) = trimmed.strip_prefix("func ") {
                let r = rest.trim_start();
                if r.starts_with('(') {
                    // Method: func (s *Server) Handle(...)
                    let close = r.find(')')?;
                    let recv = r[1..close].trim().to_string();
                    let name = extract_ident(r[close + 1..].trim_start())?;
                    return Some((name, OutlineKind::Method, Some(recv)));
                }
                let name = extract_ident(r)?;
                return Some((name, OutlineKind::Function, None));
            }
            if let Some(rest) = trimmed.strip_prefix("type ") {
                let name = extract_ident(rest.trim_start())?;
                let kind = if trimmed.contains(" struct") {
                    OutlineKind::Struct
                } else if trimmed.contains(" interface") {
                    OutlineKind::Interface
                } else {
                    OutlineKind::Const
                };
                return Some((name, kind, None));
            }
            None
        }
        EditorLanguage::Rust => {
            let s = strip_rust_visibility(trimmed);
            if let Some(rest) = s
                .strip_prefix("async fn ")
                .or_else(|| s.strip_prefix("unsafe fn "))
                .or_else(|| s.strip_prefix("const fn "))
                .or_else(|| s.strip_prefix("fn "))
            {
                return Some((extract_ident(rest)?, OutlineKind::Function, None));
            }
            if let Some(rest) = s.strip_prefix("struct ") {
                return Some((extract_ident(rest)?, OutlineKind::Struct, None));
            }
            if let Some(rest) = s.strip_prefix("enum ") {
                return Some((extract_ident(rest)?, OutlineKind::Enum, None));
            }
            if let Some(rest) = s.strip_prefix("trait ") {
                return Some((extract_ident(rest)?, OutlineKind::Trait, None));
            }
            if let Some(rest) = s.strip_prefix("mod ") {
                return Some((extract_ident(rest)?, OutlineKind::Module, None));
            }
            if let Some(rest) = s.strip_prefix("impl") {
                if rest.starts_with(' ') || rest.starts_with('<') {
                    let header = rest.split('{').next().unwrap_or(rest).trim();
                    let name = header
                        .split_whitespace()
                        .last()
                        .unwrap_or(header)
                        .trim_end_matches('{')
                        .to_string();
                    if !name.is_empty() {
                        return Some((name, OutlineKind::Impl, Some(header.to_string())));
                    }
                }
            }
            None
        }
        EditorLanguage::TypeScript | EditorLanguage::JavaScript => {
            let mut s = trimmed;
            for prefix in [
                "export ",
                "default ",
                "abstract ",
                "async ",
                "public ",
                "private ",
                "protected ",
                "static ",
            ] {
                if let Some(rest) = s.strip_prefix(prefix) {
                    s = rest.trim_start();
                }
            }
            if let Some(rest) = s.strip_prefix("class ") {
                return Some((extract_ident(rest)?, OutlineKind::Class, None));
            }
            if let Some(rest) = s.strip_prefix("interface ") {
                return Some((extract_ident(rest)?, OutlineKind::Interface, None));
            }
            if let Some(rest) = s.strip_prefix("enum ") {
                return Some((extract_ident(rest)?, OutlineKind::Enum, None));
            }
            if let Some(rest) = s.strip_prefix("function ") {
                return Some((extract_ident(rest)?, OutlineKind::Function, None));
            }
            // Class method like `handleRequest(req: Req) {`
            if trimmed.ends_with('{')
                && trimmed.contains('(')
                && !trimmed.starts_with("if")
                && !trimmed.starts_with("for")
                && !trimmed.starts_with("while")
                && !trimmed.starts_with("switch")
                && !trimmed.starts_with("catch")
            {
                if let Some(name) = extract_ident(s) {
                    if s[name.len()..].trim_start().starts_with('(') {
                        return Some((name, OutlineKind::Method, None));
                    }
                }
            }
            None
        }
        EditorLanguage::Php => {
            let mut s = trimmed;
            for prefix in [
                "final ",
                "abstract ",
                "readonly ",
                "public ",
                "private ",
                "protected ",
                "static ",
            ] {
                if let Some(rest) = s.strip_prefix(prefix) {
                    s = rest.trim_start();
                }
            }
            if let Some(rest) = s.strip_prefix("class ") {
                return Some((extract_ident(rest)?, OutlineKind::Class, None));
            }
            if let Some(rest) = s.strip_prefix("interface ") {
                return Some((extract_ident(rest)?, OutlineKind::Interface, None));
            }
            if let Some(rest) = s.strip_prefix("trait ") {
                return Some((extract_ident(rest)?, OutlineKind::Trait, None));
            }
            if let Some(rest) = s.strip_prefix("enum ") {
                return Some((extract_ident(rest)?, OutlineKind::Enum, None));
            }
            if let Some(rest) = s.strip_prefix("function ") {
                return Some((extract_ident(rest)?, OutlineKind::Function, None));
            }
            None
        }
        EditorLanguage::Java => {
            let mut s = trimmed;
            for prefix in [
                "public ",
                "private ",
                "protected ",
                "abstract ",
                "final ",
                "static ",
            ] {
                if let Some(rest) = s.strip_prefix(prefix) {
                    s = rest.trim_start();
                }
            }
            if let Some(rest) = s.strip_prefix("class ") {
                return Some((extract_ident(rest)?, OutlineKind::Class, None));
            }
            if let Some(rest) = s.strip_prefix("interface ") {
                return Some((extract_ident(rest)?, OutlineKind::Interface, None));
            }
            if let Some(rest) = s.strip_prefix("enum ") {
                return Some((extract_ident(rest)?, OutlineKind::Enum, None));
            }
            if let Some(rest) = s.strip_prefix("record ") {
                return Some((extract_ident(rest)?, OutlineKind::Struct, None));
            }
            None
        }
        _ => None,
    }
}

fn strip_rust_visibility(s: &str) -> &str {
    if let Some(rest) = s.strip_prefix("pub(") {
        if let Some(end) = rest.find(')') {
            return rest[end + 1..].trim_start();
        }
    }
    s.strip_prefix("pub ").map(str::trim_start).unwrap_or(s)
}

fn extract_ident(s: &str) -> Option<String> {
    let trimmed = s.trim_start();
    let ident: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if ident.is_empty() {
        None
    } else {
        Some(ident)
    }
}

fn nest_by_range(items: Vec<OutlineItem>) -> Vec<OutlineItem> {
    let mut roots: Vec<OutlineItem> = Vec::new();
    for item in items {
        insert_into_outline(&mut roots, item);
    }
    roots
}

fn insert_into_outline(siblings: &mut Vec<OutlineItem>, mut item: OutlineItem) {
    for parent in siblings.iter_mut().rev() {
        if parent.start_line < item.start_line && item.end_line <= parent.end_line {
            // Reclassify functions inside impl/class/trait as methods.
            if item.kind == OutlineKind::Function
                && matches!(
                    parent.kind,
                    OutlineKind::Class
                        | OutlineKind::Impl
                        | OutlineKind::Trait
                        | OutlineKind::Interface
                )
            {
                item.kind = OutlineKind::Method;
            }
            insert_into_outline(&mut parent.children, item);
            return;
        }
    }
    siblings.push(item);
}

fn nest_by_level(flat: Vec<(usize, OutlineItem)>) -> Vec<OutlineItem> {
    let mut stack: Vec<(usize, OutlineItem)> = Vec::new();
    let mut roots: Vec<OutlineItem> = Vec::new();
    for (lvl, item) in flat {
        while let Some((top_lvl, _)) = stack.last() {
            if *top_lvl >= lvl {
                let (_, finished) = stack.pop().unwrap();
                if let Some((_, parent)) = stack.last_mut() {
                    parent.children.push(finished);
                } else {
                    roots.push(finished);
                }
            } else {
                break;
            }
        }
        stack.push((lvl, item));
    }
    while let Some((_, finished)) = stack.pop() {
        if let Some((_, parent)) = stack.last_mut() {
            parent.children.push(finished);
        } else {
            roots.push(finished);
        }
    }
    roots
}

/// Single segment in the editor breadcrumb trail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreadcrumbItem {
    pub name: String,
    pub kind: OutlineKind,
    pub line: usize,
}

/// Returns the breadcrumb chain of enclosing outline symbols at 0-based `line`.
pub fn breadcrumbs_at_line(outline: &[OutlineItem], line: usize) -> Vec<BreadcrumbItem> {
    let mut trail = Vec::new();
    collect_breadcrumbs(outline, line, &mut trail);
    trail
}

fn collect_breadcrumbs(items: &[OutlineItem], line: usize, out: &mut Vec<BreadcrumbItem>) {
    for item in items {
        if item.start_line <= line && line <= item.end_line {
            out.push(BreadcrumbItem {
                name: item.name.clone(),
                kind: item.kind,
                line: item.start_line,
            });
            collect_breadcrumbs(&item.children, line, out);
            return;
        }
    }
}

/// Sticky scroll header pinned at the top of the editor viewport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StickyHeader {
    pub line: usize,
    pub text: String,
    pub name: String,
    pub kind: OutlineKind,
}

/// Computes up to `max_headers` sticky scroll scope headers enclosing `top_visible_line`.
pub fn sticky_scroll_headers(
    text: &str,
    outline: &[OutlineItem],
    top_visible_line: usize,
    max_headers: usize,
) -> Vec<StickyHeader> {
    if max_headers == 0 {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut headers = Vec::new();
    collect_sticky(outline, &lines, top_visible_line, max_headers, &mut headers);
    headers
}

fn collect_sticky(
    items: &[OutlineItem],
    lines: &[&str],
    top_line: usize,
    max_headers: usize,
    out: &mut Vec<StickyHeader>,
) {
    if out.len() >= max_headers {
        return;
    }
    for item in items {
        if item.start_line < top_line && top_line <= item.end_line {
            let line_text = lines
                .get(item.start_line)
                .map(|l| l.trim().to_string())
                .unwrap_or_else(|| item.name.clone());
            out.push(StickyHeader {
                line: item.start_line,
                text: line_text,
                name: item.name.clone(),
                kind: item.kind,
            });
            collect_sticky(&item.children, lines, top_line, max_headers, out);
            return;
        }
    }
}

/// Vertical indentation guide spanning contiguous indented lines.
///
/// For 1-based indent `level`, `column = (level - 1) * tab_width` aligns vertically with the
/// opening block header above the indented body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndentGuide {
    pub start_line: usize,
    pub end_line: usize,
    pub column: usize,
    pub level: usize,
}

/// Computes vertical indentation guides across `text` using `tab_width` columns per indent level.
pub fn indent_guides(text: &str, tab_width: usize) -> Vec<IndentGuide> {
    let tab_w = tab_width.max(1);
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }

    // Raw indent level for non-empty lines; None for blank lines.
    let mut levels: Vec<Option<usize>> = lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                None
            } else {
                Some(visual_indent(l, tab_w) / tab_w)
            }
        })
        .collect();

    // Interpolate blank lines using min(prev_non_blank, next_non_blank).
    for i in 0..levels.len() {
        if levels[i].is_none() {
            let prev = (0..i).rev().find_map(|k| levels[k]).unwrap_or(0);
            let next = ((i + 1)..levels.len()).find_map(|k| levels[k]).unwrap_or(0);
            levels[i] = Some(prev.min(next));
        }
    }

    let concrete: Vec<usize> = levels.into_iter().map(|l| l.unwrap_or(0)).collect();
    let max_level = concrete.iter().copied().max().unwrap_or(0);
    let mut guides = Vec::new();

    for level in 1..=max_level {
        let mut start: Option<usize> = None;
        for (line_idx, &lvl) in concrete.iter().enumerate() {
            if lvl >= level {
                if start.is_none() {
                    start = Some(line_idx);
                }
            } else if let Some(s) = start.take() {
                guides.push(IndentGuide {
                    start_line: s,
                    end_line: line_idx - 1,
                    column: (level - 1) * tab_w,
                    level,
                });
            }
        }
        if let Some(s) = start {
            guides.push(IndentGuide {
                start_line: s,
                end_line: concrete.len() - 1,
                column: (level - 1) * tab_w,
                level,
            });
        }
    }

    guides.sort_by_key(|g| (g.start_line, g.level));
    guides
}

fn visual_indent(line: &str, tab_width: usize) -> usize {
    let mut cols = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => cols += 1,
            b'\t' => cols += tab_width - (cols % tab_width),
            _ => break,
        }
    }
    cols
}

/// Kind of inline LSP inlay hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InlayHintKind {
    Type,
    Parameter,
    Other,
}

/// Inline inlay hint inserted visually at `(line, col)` without modifying buffer bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlayHint {
    pub line: usize,
    pub col: usize,
    pub label: String,
    pub kind: InlayHintKind,
}

/// Inline debugger variable value displayed at the end of `line` while stopped at a frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineDebugValue {
    pub line: usize,
    pub label: String,
}

/// Kind of inline block widget inserted between buffer lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlockWidgetKind {
    DiffHunk,
    ReviewComment,
    Diagnostic,
    CodeLens,
}

/// Multi-row block widget anchored beneath `after_buffer_line`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockWidget {
    pub id: String,
    pub after_buffer_line: usize,
    pub height_rows: usize,
    pub kind: BlockWidgetKind,
    pub content: String,
}

/// 0-based buffer line and Unicode character column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BufferPoint {
    pub line: usize,
    pub col: usize,
}

impl BufferPoint {
    pub const fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

/// 0-based visual display row and visual character column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DisplayPoint {
    pub row: usize,
    pub col: usize,
}

impl DisplayPoint {
    pub const fn new(row: usize, col: usize) -> Self {
        Self { row, col }
    }
}

/// Description of one visual row in `DisplayMap`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayRowKind {
    Code {
        buffer_line: usize,
        folded_suffix: Option<String>,
        inline_debug: Vec<String>,
    },
    BlockWidget {
        widget_id: String,
        widget_row: usize,
        after_buffer_line: usize,
    },
}

/// Coordinate transformation layer mapping buffer `(line, col)` <-> visual `(row, col)`
/// across collapsed folds, inlay hints, inline debug values, and inserted block widgets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayMap {
    rows: Vec<DisplayRowKind>,
    buffer_line_to_row: Vec<usize>,
    inlay_hints_by_line: BTreeMap<usize, Vec<InlayHint>>,
    line_char_lengths: Vec<usize>,
}

impl DisplayMap {
    /// Builds a `DisplayMap` snapshot for `rope` with active folds, inlay hints,
    /// inline debug values, and block widgets.
    pub fn build(
        rope: &RopeBuffer,
        folds: &FoldState,
        inlay_hints: &[InlayHint],
        debug_values: &[InlineDebugValue],
        block_widgets: &[BlockWidget],
    ) -> Self {
        let line_count = rope.line_count();
        let mut line_char_lengths = Vec::with_capacity(line_count);
        for l in 0..line_count {
            line_char_lengths.push(rope.line_len_chars(l));
        }

        let mut hints_by_line: BTreeMap<usize, Vec<InlayHint>> = BTreeMap::new();
        for h in inlay_hints {
            hints_by_line.entry(h.line).or_default().push(h.clone());
        }
        for list in hints_by_line.values_mut() {
            list.sort_by_key(|h| h.col);
        }

        let mut debug_by_line: BTreeMap<usize, Vec<String>> = BTreeMap::new();
        for d in debug_values {
            debug_by_line
                .entry(d.line)
                .or_default()
                .push(d.label.clone());
        }

        let mut widgets_after_line: BTreeMap<usize, Vec<&BlockWidget>> = BTreeMap::new();
        for w in block_widgets {
            widgets_after_line
                .entry(w.after_buffer_line)
                .or_default()
                .push(w);
        }

        let mut rows = Vec::with_capacity(line_count);
        let mut buffer_line_to_row = vec![0usize; line_count];

        for line in 0..line_count {
            if let Some(enclosing) = folds.enclosing_collapsed_fold(line) {
                // Hidden lines map to the visual row of their enclosing fold header.
                buffer_line_to_row[line] = buffer_line_to_row[enclosing.start_line];
                continue;
            }

            let row_idx = rows.len();
            buffer_line_to_row[line] = row_idx;

            let folded_suffix = if folds.is_folded(line) {
                folds.fold_starting_at(line).map(|f| f.placeholder.clone())
            } else {
                None
            };
            let inline_debug = debug_by_line.remove(&line).unwrap_or_default();

            rows.push(DisplayRowKind::Code {
                buffer_line: line,
                folded_suffix,
                inline_debug,
            });

            if let Some(widgets) = widgets_after_line.get(&line) {
                for w in widgets {
                    for wr in 0..w.height_rows {
                        rows.push(DisplayRowKind::BlockWidget {
                            widget_id: w.id.clone(),
                            widget_row: wr,
                            after_buffer_line: line,
                        });
                    }
                }
            }
        }

        Self {
            rows,
            buffer_line_to_row,
            inlay_hints_by_line: hints_by_line,
            line_char_lengths,
        }
    }

    pub fn visual_row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn row_info(&self, visual_row: usize) -> Option<&DisplayRowKind> {
        self.rows.get(visual_row)
    }

    /// Maps a buffer `(line, col)` coordinate to visual `(row, col)`.
    pub fn buffer_to_display(&self, point: BufferPoint) -> DisplayPoint {
        if self.buffer_line_to_row.is_empty() {
            return DisplayPoint::default();
        }
        let clamped_line = point.line.min(self.buffer_line_to_row.len() - 1);
        let row = self.buffer_line_to_row[clamped_line];

        // If `clamped_line` was folded under an earlier header line, place at header end.
        if let Some(DisplayRowKind::Code { buffer_line, .. }) = self.rows.get(row) {
            if *buffer_line != clamped_line {
                let header_len = self.line_char_lengths[*buffer_line];
                let col = self.buffer_col_to_display_col(*buffer_line, header_len);
                return DisplayPoint::new(row, col);
            }
        }

        let col = self.buffer_col_to_display_col(clamped_line, point.col);
        DisplayPoint::new(row, col)
    }

    /// Maps a visual `(row, col)` coordinate back to buffer `(line, col)`.
    pub fn display_to_buffer(&self, point: DisplayPoint) -> BufferPoint {
        if self.rows.is_empty() {
            return BufferPoint::default();
        }
        let clamped_row = point.row.min(self.rows.len() - 1);
        match &self.rows[clamped_row] {
            DisplayRowKind::Code { buffer_line, .. } => {
                let buf_col = self.display_col_to_buffer_col(*buffer_line, point.col);
                let max_col = self
                    .line_char_lengths
                    .get(*buffer_line)
                    .copied()
                    .unwrap_or(0);
                BufferPoint::new(*buffer_line, buf_col.min(max_col))
            }
            DisplayRowKind::BlockWidget {
                after_buffer_line, ..
            } => {
                let max_col = self
                    .line_char_lengths
                    .get(*after_buffer_line)
                    .copied()
                    .unwrap_or(0);
                BufferPoint::new(*after_buffer_line, max_col)
            }
        }
    }

    /// Renders the visual text of `visual_row` including inlay hints, fold placeholder,
    /// and inline debugger values.
    pub fn visual_line_text(&self, rope: &RopeBuffer, visual_row: usize) -> String {
        let Some(row) = self.rows.get(visual_row) else {
            return String::new();
        };
        match row {
            DisplayRowKind::BlockWidget {
                widget_id,
                widget_row,
                ..
            } => {
                format!("[widget:{widget_id}:{widget_row}]")
            }
            DisplayRowKind::Code {
                buffer_line,
                folded_suffix,
                inline_debug,
            } => {
                let raw = rope.line(*buffer_line);
                let mut out = String::with_capacity(raw.len() + 32);
                if let Some(hints) = self.inlay_hints_by_line.get(buffer_line) {
                    let chars: Vec<char> = raw.chars().collect();
                    let mut prev_col = 0usize;
                    for h in hints {
                        let col = h.col.min(chars.len());
                        if col > prev_col {
                            for &c in &chars[prev_col..col] {
                                out.push(c);
                            }
                            prev_col = col;
                        }
                        out.push_str(&h.label);
                    }
                    for &c in &chars[prev_col..] {
                        out.push(c);
                    }
                } else {
                    out.push_str(&raw);
                }

                if let Some(placeholder) = folded_suffix {
                    out.push(' ');
                    out.push_str(placeholder);
                }
                if !inline_debug.is_empty() {
                    out.push_str("  // ");
                    out.push_str(&inline_debug.join(", "));
                }
                out
            }
        }
    }

    fn buffer_col_to_display_col(&self, line: usize, buf_col: usize) -> usize {
        let Some(hints) = self.inlay_hints_by_line.get(&line) else {
            return buf_col;
        };
        let mut extra = 0usize;
        for h in hints {
            if h.col <= buf_col {
                extra += h.label.chars().count();
            } else {
                break;
            }
        }
        buf_col + extra
    }

    fn display_col_to_buffer_col(&self, line: usize, disp_col: usize) -> usize {
        let Some(hints) = self.inlay_hints_by_line.get(&line) else {
            return disp_col;
        };
        let mut buf_col = disp_col;
        for h in hints {
            let w = h.label.chars().count();
            if buf_col < h.col {
                break;
            }
            if buf_col < h.col + w {
                return h.col;
            }
            buf_col -= w;
        }
        buf_col
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_brace_and_indentation_folds_and_toggles_state() {
        let go_src = "package main\n\nfunc main() {\n\tif true {\n\t\tprintln(\"hi\")\n\t}\n}\n";
        let mut state = FoldState::from_text(go_src, EditorLanguage::Go);
        assert!(state
            .regions()
            .iter()
            .any(|r| r.start_line == 2 && r.end_line == 6));
        assert!(state
            .regions()
            .iter()
            .any(|r| r.start_line == 3 && r.end_line == 5));

        assert!(!state.is_line_hidden(4));
        assert!(state.toggle(3));
        assert!(state.is_line_hidden(4));
        assert!(state.is_line_hidden(5));
        assert!(!state.is_line_hidden(3));
        assert!(!state.is_line_hidden(6));

        assert!(!state.toggle(3));
        assert!(!state.is_line_hidden(4));

        // Python indentation folds
        let py_src = "def outer():\n    if cond:\n        x = 1\n        y = 2\n    return x\n";
        let py_folds = compute_folds(py_src, EditorLanguage::Python);
        assert!(py_folds
            .iter()
            .any(|r| r.start_line == 0 && r.end_line == 4));
        assert!(py_folds
            .iter()
            .any(|r| r.start_line == 1 && r.end_line == 3));
    }

    #[test]
    fn outline_breadcrumbs_sticky_scroll_and_indent_guides() {
        let rs = "\
struct Service {
    port: u16,
}

impl Service {
    pub fn start(&self) {
        if self.port > 0 {
            run();
        }
    }
}
";
        let outline = compute_outline(rs, EditorLanguage::Rust);
        assert_eq!(outline.len(), 2);
        assert_eq!(outline[0].name, "Service");
        assert_eq!(outline[1].kind, OutlineKind::Impl);
        assert_eq!(outline[1].children.len(), 1);
        assert_eq!(outline[1].children[0].name, "start");
        assert_eq!(outline[1].children[0].kind, OutlineKind::Method);

        let crumbs = breadcrumbs_at_line(&outline, 7);
        let names: Vec<&str> = crumbs.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["Service", "start"]);

        let sticky = sticky_scroll_headers(rs, &outline, 7, 4);
        assert_eq!(sticky.len(), 2);
        assert_eq!(sticky[0].line, 4);
        assert_eq!(sticky[1].line, 5);

        let guides = indent_guides(rs, 4);
        // Line 7 (`            run();`) has 12 spaces -> levels 1, 2, 3.
        assert!(guides.iter().any(|g| g.level == 1 && g.column == 0));
        assert!(guides.iter().any(|g| g.level == 2 && g.column == 4));
        assert!(guides.iter().any(|g| g.level == 3 && g.column == 8));
    }

    #[test]
    fn display_map_handles_folds_inlay_hints_debug_values_and_block_widgets() {
        let src = "let x = 1;\nfn f() {\n    let y = 2;\n    y\n}\nlet z = 3;";
        let rope = RopeBuffer::from_str(src);
        let mut folds = FoldState::from_text(src, EditorLanguage::Rust);
        assert!(folds.fold(1)); // collapses lines 2..=4 under line 1

        let hints = vec![
            InlayHint {
                line: 0,
                col: 5,
                label: ": i32".to_string(),
                kind: InlayHintKind::Type,
            },
            InlayHint {
                line: 5,
                col: 5,
                label: ": i32".to_string(),
                kind: InlayHintKind::Type,
            },
        ];
        let debug = vec![InlineDebugValue {
            line: 0,
            label: "x = 1".to_string(),
        }];
        let widgets = vec![BlockWidget {
            id: "review-1".to_string(),
            after_buffer_line: 1,
            height_rows: 2,
            kind: BlockWidgetKind::ReviewComment,
            content: "Looks good!".to_string(),
        }];

        let map = DisplayMap::build(&rope, &folds, &hints, &debug, &widgets);
        // Visible rows: line 0 (row 0), line 1 folded (row 1), 2 widget rows (rows 2,3), line 5 (row 4) = 5 rows!
        assert_eq!(map.visual_row_count(), 5);
        assert_eq!(
            map.buffer_to_display(BufferPoint::new(5, 0)),
            DisplayPoint::new(4, 0)
        );
        assert_eq!(
            map.buffer_to_display(BufferPoint::new(5, 6)),
            DisplayPoint::new(4, 11)
        );
        assert_eq!(
            map.display_to_buffer(DisplayPoint::new(4, 11)),
            BufferPoint::new(5, 6)
        );

        // Clicking inside the inlay hint `: i32` on line 0 (cols 5..10) clamps to buffer col 5.
        assert_eq!(
            map.display_to_buffer(DisplayPoint::new(0, 7)),
            BufferPoint::new(0, 5)
        );

        // Round-trip every buffer col on line 0.
        for c in 0..=rope.line_len_chars(0) {
            let p = BufferPoint::new(0, c);
            assert_eq!(map.display_to_buffer(map.buffer_to_display(p)), p);
        }

        // Hidden buffer line 3 maps to fold header row 1.
        assert_eq!(map.buffer_to_display(BufferPoint::new(3, 4)).row, 1);

        // Visual line rendering includes inlay hint + inline debug value.
        assert_eq!(map.visual_line_text(&rope, 0), "let x: i32 = 1;  // x = 1");
        assert!(map.visual_line_text(&rope, 1).contains("{ ... }"));
    }
}
