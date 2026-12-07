//! Go: package import paths follow moved/renamed package directories.
//! (Go imports name directories, so renaming a single `.go` file needs no edits.)

use std::cmp::Reverse;
use std::sync::OnceLock;

use regex::Regex;

use super::{dir_of, ext_of, strip_dir, Ctx, PathMove, PlanNote, ReferenceKind};
use crate::metadata::GoModuleInfo;

/// Import path of workspace directory `dir` inside the innermost Go module containing it.
fn import_path(modules: &[GoModuleInfo], dir: &str) -> Option<String> {
    modules
        .iter()
        .filter_map(|m| strip_dir(dir, &m.rel_dir).map(|sub| (m, sub)))
        .max_by_key(|(m, _)| m.rel_dir.len())
        .map(|(m, sub)| {
            if sub.is_empty() {
                m.module_path.clone()
            } else {
                format!("{}/{}", m.module_path, sub)
            }
        })
}

/// Byte spans of import path literals (without quotes).
fn import_spans(content: &str) -> Vec<(usize, usize)> {
    static RE: OnceLock<(Regex, Regex, Regex)> = OnceLock::new();
    let (block, single, string) = RE.get_or_init(|| {
        (
            Regex::new(r"(?s)\bimport\s*\(([^)]*)\)").expect("go import block regex"),
            Regex::new(r#"(?m)^[ \t]*import[ \t]+(?:[\w.]+[ \t]+)?"([^"\n]+)""#)
                .expect("go import regex"),
            Regex::new(r#""([^"\n]+)""#).expect("go string regex"),
        )
    });
    let mut spans = Vec::new();
    for cap in block.captures_iter(content) {
        let Some(inner) = cap.get(1) else { continue };
        for s in string.captures_iter(inner.as_str()) {
            if let Some(g) = s.get(1) {
                spans.push((inner.start() + g.start(), inner.start() + g.end()));
            }
        }
    }
    for cap in single.captures_iter(content) {
        if let Some(g) = cap.get(1) {
            spans.push((g.start(), g.end()));
        }
    }
    spans
}

pub(super) fn plan_go(ctx: &mut Ctx, moves: &[PathMove]) {
    let modules = ctx.snapshot.go_modules;
    let mut prefixes: Vec<(String, String)> = Vec::new();
    for m in moves {
        if m.is_dir {
            if !ctx.has_files_with_ext_under(&m.old, &["go"]) {
                continue;
            }
            if let (Some(old), Some(new)) =
                (import_path(modules, &m.old), import_path(modules, &m.new))
            {
                if old != new {
                    prefixes.push((old, new));
                }
            }
        } else if ext_of(&m.old) == "go" && dir_of(&m.old) != dir_of(&m.new) {
            ctx.note(PlanNote::GoFileMovedBetweenPackages(m.new.clone()));
        }
    }
    if prefixes.is_empty() {
        return;
    }
    prefixes.sort_by_key(|(old, _)| Reverse(old.len()));
    for file in ctx.files_with_ext(&["go"]) {
        let Some(content) = ctx.content(&file) else {
            continue;
        };
        let new_file = ctx.mapper.map(&file);
        let mut found = Vec::new();
        for (s, e) in import_spans(&content) {
            let path = &content[s..e];
            for (old, new) in &prefixes {
                if path == old
                    || path
                        .strip_prefix(old.as_str())
                        .is_some_and(|r| r.starts_with('/'))
                {
                    found.push((s, e, format!("{new}{}", &path[old.len()..])));
                    break;
                }
            }
        }
        for (s, e, text) in found {
            ctx.out
                .push(&new_file, &content, s, e, text, ReferenceKind::Import);
        }
    }
}
