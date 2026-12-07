//! Rust: renaming a module file (`utils.rs`) or module directory (`utils/mod.rs`) in place
//! rewrites `mod utils;`, `utils::…` / `self::utils` in the parent module, `super::utils` in
//! sibling modules, `crate::path::utils` inside the crate and `crate_name::path::utils` in
//! other crates of the workspace.

use regex::Regex;

use super::{
    dir_of, ext_of, file_name, join, stem_of, strip_dir, Ctx, PathMove, PlanNote, ReferenceKind,
};

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// `[package] name` of a `Cargo.toml`, as a Rust identifier.
fn crate_ident(cargo_toml: &str) -> Option<String> {
    let mut in_package = false;
    for line in cargo_toml.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            in_package = t == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = t.strip_prefix("name") {
                let value = rest
                    .trim_start()
                    .strip_prefix('=')?
                    .trim()
                    .trim_matches('"');
                return Some(value.replace('-', "_"));
            }
        }
    }
    None
}

pub(super) fn plan_rust(ctx: &mut Ctx, moves: &[PathMove]) {
    for m in moves {
        let involved = if m.is_dir {
            ctx.has_files_with_ext_under(&m.old, &["rs"])
        } else {
            ext_of(&m.old) == "rs"
        };
        if !involved {
            continue;
        }
        if dir_of(&m.old) != dir_of(&m.new) {
            ctx.note(PlanNote::RustModuleMoved(m.new.clone()));
            continue;
        }
        let (old_name, new_name) = if m.is_dir {
            if !ctx.has(&join(&m.old, "mod.rs")) {
                let companion = format!("{}.rs", m.old);
                if ctx.has(&companion) {
                    ctx.note(PlanNote::RustCompanion(companion));
                }
                continue;
            }
            (file_name(&m.old).to_string(), file_name(&m.new).to_string())
        } else {
            let stem = stem_of(&m.old);
            if matches!(stem, "main" | "lib" | "mod" | "build") || ext_of(&m.new) != "rs" {
                continue;
            }
            let companion_dir = join(dir_of(&m.old), stem);
            if ctx.is_dir(&companion_dir) {
                ctx.note(PlanNote::RustCompanion(companion_dir));
            }
            (stem.to_string(), stem_of(&m.new).to_string())
        };
        if old_name != new_name && is_ident(&new_name) && is_ident(&old_name) {
            rename_module(ctx, dir_of(&m.old), &old_name, &new_name, &m.old);
        }
    }
}

fn push_matches(ctx: &mut Ctx, file: &str, re: &Regex, new_name: &str, kind: ReferenceKind) {
    let Some(content) = ctx.content(file) else {
        return;
    };
    let new_file = ctx.mapper.map(file);
    let spans: Vec<(usize, usize)> = re
        .captures_iter(&content)
        .filter_map(|c| c.get(1).map(|g| (g.start(), g.end())))
        .collect();
    for (s, e) in spans {
        ctx.out
            .push(&new_file, &content, s, e, new_name.to_string(), kind);
    }
}

fn rename_module(ctx: &mut Ctx, dir: &str, old: &str, new: &str, entry: &str) {
    let mut candidates = vec![
        join(dir, "mod.rs"),
        join(dir, "lib.rs"),
        join(dir, "main.rs"),
    ];
    if !dir.is_empty() {
        candidates.push(format!("{dir}.rs"));
    }
    let Some(parent) = candidates.into_iter().find(|c| ctx.has(c)) else {
        return;
    };
    let esc = regex::escape(old);

    // 1. Parent module: declaration, relative paths, `self::old`.
    let decl = Regex::new(&format!(
        r"(?m)^[ \t]*(?:#\[[^\]\n]*\][ \t]*)*(?:pub(?:\([^)\n]*\))?[ \t]+)?mod[ \t]+({esc})\b"
    ));
    let rel = Regex::new(&format!(r"(?m)(?:^|[^\w:])({esc})::"));
    let selfp = Regex::new(&format!(r"\bself::({esc})\b"));
    for re in [decl, rel, selfp].into_iter().flatten() {
        push_matches(ctx, &parent, &re, new, ReferenceKind::ModuleDecl);
    }

    // 2. Sibling modules: `super::old`.
    if let Ok(sup) = Regex::new(&format!(r"\bsuper::({esc})\b")) {
        let siblings: Vec<String> = ctx
            .files_with_ext(&["rs"])
            .into_iter()
            .filter(|f| dir_of(f) == dir && *f != parent && f != entry)
            .collect();
        for f in siblings {
            push_matches(ctx, &f, &sup, new, ReferenceKind::Usage);
        }
    }

    // 3. Absolute paths: `crate::a::b::old` inside the crate, `name::a::b::old` elsewhere.
    let mut root = dir.to_string();
    let crate_root = loop {
        if ctx.has(&join(&root, "lib.rs")) || ctx.has(&join(&root, "main.rs")) {
            break Some(root.clone());
        }
        if root.is_empty() {
            break None;
        }
        root = dir_of(&root).to_string();
    };
    let Some(crate_root) = crate_root else { return };
    let segments: Vec<&str> = strip_dir(dir, &crate_root)
        .unwrap_or("")
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let mut prefix = String::new();
    for s in &segments {
        prefix.push_str(&regex::escape(s));
        prefix.push_str("::");
    }
    let rs_files = ctx.files_with_ext(&["rs"]);
    if let Ok(abs) = Regex::new(&format!(r"\bcrate::{prefix}({esc})\b")) {
        for f in rs_files
            .iter()
            .filter(|f| strip_dir(f, &crate_root).is_some())
        {
            push_matches(ctx, f, &abs, new, ReferenceKind::Usage);
        }
    }
    let manifest = join(dir_of(&crate_root), "Cargo.toml");
    let name = if crate_root.is_empty() {
        None
    } else {
        ctx.content(&manifest).and_then(|c| crate_ident(&c))
    };
    if let Some(name) = name {
        if let Ok(ext) = Regex::new(&format!(r"\b{}::{prefix}({esc})\b", regex::escape(&name))) {
            for f in rs_files
                .iter()
                .filter(|f| strip_dir(f, &crate_root).is_none())
            {
                push_matches(ctx, f, &ext, new, ReferenceKind::Usage);
            }
        }
    }
}
