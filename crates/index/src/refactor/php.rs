//! PHP: `require/include __DIR__ . '/…'` paths and PSR-4 classes (namespace, declaration,
//! `use` imports, fully qualified names and short-name usages).

use std::rc::Rc;
use std::sync::OnceLock;

use regex::Regex;

use super::{
    dir_of, ext_of, join, normalize, relative_spec, strip_dir, word_occurrences, Ctx, PathMove,
    PlanNote, ReferenceKind,
};

fn regexes() -> &'static (Regex, Regex, Regex, Regex) {
    static RE: OnceLock<(Regex, Regex, Regex, Regex)> = OnceLock::new();
    RE.get_or_init(|| {
        (
            Regex::new(r#"(?:__DIR__|dirname\(\s*__FILE__\s*\))\s*\.\s*['"](/[^'"\n]+)['"]"#).expect("php dir require regex"),
            Regex::new(r#"\b(?:require|include)(?:_once)?\s*\(?\s*['"]([^'"\n]+)['"]"#).expect("php require regex"),
            Regex::new(r"(?m)^[ \t]*namespace[ \t]+\\?([A-Za-z_][\w\\]*)[ \t]*;").expect("php namespace regex"),
            Regex::new(r"(?m)^[ \t]*use[ \t]+\\?([A-Za-z_][\w\\]*)(?:[ \t]+as[ \t]+([A-Za-z_]\w*))?[ \t]*;").expect("php use regex"),
        )
    })
}

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c == '_' || c.is_alphabetic())
        && chars.all(|c| c == '_' || c.is_alphanumeric())
}

fn split_fqn(fqn: &str) -> (&str, &str) {
    fqn.rsplit_once('\\').unwrap_or(("", fqn))
}

fn load_psr4(ctx: &mut Ctx) -> Vec<(String, String)> {
    let Some(raw) = ctx.content("composer.json") else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let mut map = Vec::new();
    for section in ["autoload", "autoload-dev"] {
        let Some(obj) = v[section]["psr-4"].as_object() else {
            continue;
        };
        for (prefix, dirs) in obj {
            let list: Vec<&str> = match dirs {
                serde_json::Value::String(s) => vec![s.as_str()],
                serde_json::Value::Array(a) => a.iter().filter_map(|d| d.as_str()).collect(),
                _ => Vec::new(),
            };
            for d in list {
                if let Some(dir) = normalize(d) {
                    map.push((prefix.clone(), dir));
                }
            }
        }
    }
    map.sort_by_key(|(_, d)| std::cmp::Reverse(d.len()));
    map
}

fn psr4_fqn(map: &[(String, String)], path: &str) -> Option<String> {
    if ext_of(path) != "php" {
        return None;
    }
    for (prefix, dir) in map {
        if let Some(rest) = strip_dir(path, dir).filter(|r| !r.is_empty()) {
            let rest = rest.strip_suffix(".php")?;
            if !rest.split('/').all(is_ident) {
                return None;
            }
            return Some(format!("{prefix}{}", rest.replace('/', "\\")));
        }
    }
    None
}

fn namespace_of(content: &str) -> Option<(String, usize, usize, usize)> {
    regexes().2.captures(content).and_then(|c| {
        let g = c.get(1)?;
        let whole = c.get(0)?;
        Some((g.as_str().to_string(), g.start(), g.end(), whole.end()))
    })
}

/// Class-reference occurrences of a short name: not variables, members or parts of other names,
/// and not inside `use` / `namespace` statements.
fn short_usages(content: &str, short: &str) -> Vec<usize> {
    let bytes = content.as_bytes();
    word_occurrences(content, short)
        .into_iter()
        .filter(|&i| {
            let prev = if i > 0 { bytes[i - 1] } else { b' ' };
            let end = i + short.len();
            let next = if end < bytes.len() { bytes[end] } else { b' ' };
            let member = i >= 2 && (&bytes[i - 2..i] == b"->" || &bytes[i - 2..i] == b"::");
            let line_start = content[..i].rfind('\n').map(|p| p + 1).unwrap_or(0);
            let head = content[line_start..i].trim_start();
            prev != b'$'
                && prev != b'\\'
                && next != b'\\'
                && !member
                && !head.starts_with("use ")
                && !head.starts_with("namespace ")
        })
        .collect()
}

/// Occurrences of a fully qualified name (`App\Models\User`, optionally `\`-prefixed).
fn fqn_occurrences(content: &str, fqn: &str) -> Vec<usize> {
    let bytes = content.as_bytes();
    content
        .match_indices(fqn)
        .map(|(i, _)| i)
        .filter(|&i| {
            let before_ok = i == 0 || {
                let p = bytes[i - 1];
                !super::is_word_byte(p)
                    && (p != b'\\' || i < 2 || !super::is_word_byte(bytes[i - 2]))
            };
            let end = i + fqn.len();
            let after_ok =
                end >= bytes.len() || !(super::is_word_byte(bytes[end]) || bytes[end] == b'\\');
            before_ok && after_ok
        })
        .collect()
}

struct ClassMove {
    old_fqn: String,
    new_fqn: String,
    old_path: String,
}

pub(super) fn plan_php(ctx: &mut Ctx, _moves: &[PathMove]) {
    let php_files = ctx.files_with_ext(&["php"]);
    if php_files.is_empty() {
        return;
    }
    plan_requires(ctx, &php_files);

    let map = load_psr4(ctx);
    if map.is_empty() {
        return;
    }
    let mut classes = Vec::new();
    for (old, new) in ctx.moved_files() {
        let (Some(old_fqn), Some(new_fqn)) = (psr4_fqn(&map, &old), psr4_fqn(&map, &new)) else {
            continue;
        };
        if old_fqn == new_fqn {
            continue;
        }
        let Some(content) = ctx.content(&old) else {
            continue;
        };
        let (old_ns, old_short) = split_fqn(&old_fqn);
        let declares = Regex::new(&format!(
            r"\b(?:class|interface|trait|enum)[ \t]+{}\b",
            regex::escape(old_short)
        ))
        .is_ok_and(|re| re.is_match(&content));
        let ns = namespace_of(&content).map(|n| n.0).unwrap_or_default();
        if declares && ns == old_ns {
            classes.push(ClassMove {
                old_fqn: old_fqn.clone(),
                new_fqn,
                old_path: old,
            });
        }
    }
    for class in &classes {
        plan_class_move(ctx, class, &php_files);
    }
}

fn plan_requires(ctx: &mut Ctx, php_files: &[String]) {
    for file in php_files {
        let Some(content) = ctx.content(file) else {
            continue;
        };
        let new_file = ctx.mapper.map(file);
        let moved = new_file != *file;
        let mut found = Vec::new();
        for cap in regexes().0.captures_iter(&content) {
            let Some(m) = cap.get(1) else { continue };
            let Some(target) = normalize(&join(dir_of(file), &m.as_str()[1..])) else {
                continue;
            };
            if !(ctx.has(&target) || ctx.is_dir(&target)) {
                continue;
            }
            let new_target = ctx.mapper.map(&target);
            if new_target == target && !moved {
                continue;
            }
            let rel = relative_spec(dir_of(&new_file), &new_target);
            let spec = format!("/{}", rel.strip_prefix("./").unwrap_or(&rel));
            found.push((m.start(), m.end(), spec));
        }
        for cap in regexes().1.captures_iter(&content) {
            let Some(m) = cap.get(1) else { continue };
            let spec = m.as_str();
            if spec.starts_with('/') || spec.contains("://") {
                continue;
            }
            let Some(target) = normalize(&join(dir_of(file), spec)) else {
                continue;
            };
            if !ctx.has(&target) {
                continue;
            }
            let new_target = ctx.mapper.map(&target);
            if new_target == target && !moved {
                continue;
            }
            let mut rel = relative_spec(dir_of(&new_file), &new_target);
            if !spec.starts_with("./") {
                if let Some(s) = rel.strip_prefix("./") {
                    rel = s.to_string();
                }
            }
            found.push((m.start(), m.end(), rel));
        }
        for (s, e, text) in found {
            ctx.out
                .push(&new_file, &content, s, e, text, ReferenceKind::Path);
        }
    }
}

fn plan_class_move(ctx: &mut Ctx, class: &ClassMove, php_files: &[String]) {
    let (old_ns, old_short) = split_fqn(&class.old_fqn);
    let (new_ns, new_short) = split_fqn(&class.new_fqn);
    let short_changed = old_short != new_short;
    let ns_changed = old_ns != new_ns;
    let doubled_old = class.old_fqn.replace('\\', "\\\\");
    let doubled_new = class.new_fqn.replace('\\', "\\\\");

    for file in php_files {
        let Some(content) = ctx.content(file) else {
            continue;
        };
        let new_file = ctx.mapper.map(file);
        let mut edits: Vec<(usize, usize, String, ReferenceKind)> = Vec::new();
        let is_class_file = *file == class.old_path;

        // Fully qualified names (imports, `\App\X::class`, strings).
        for i in fqn_occurrences(&content, &class.old_fqn) {
            edits.push((
                i,
                i + class.old_fqn.len(),
                class.new_fqn.clone(),
                ReferenceKind::Import,
            ));
        }
        for (i, _) in content.match_indices(&doubled_old) {
            edits.push((
                i,
                i + doubled_old.len(),
                doubled_new.clone(),
                ReferenceKind::Usage,
            ));
        }

        let file_ns = namespace_of(&content);
        let imports: Vec<(String, Option<String>)> = regexes()
            .3
            .captures_iter(&content)
            .filter_map(|c| {
                Some((
                    c.get(1)?.as_str().to_string(),
                    c.get(2).map(|a| a.as_str().to_string()),
                ))
            })
            .collect();
        let imported_plain = imports
            .iter()
            .any(|(f, a)| *f == class.old_fqn && a.is_none());
        let shadowed = imports.iter().any(|(f, a)| {
            *f != class.old_fqn && (split_fqn(f).1 == old_short || a.as_deref() == Some(old_short))
        });
        let same_ns = file_ns.as_ref().is_some_and(|n| n.0 == old_ns) && !shadowed;

        if is_class_file {
            if let Some((_, s, e, _)) = &file_ns {
                if ns_changed {
                    edits.push((*s, *e, new_ns.to_string(), ReferenceKind::Namespace));
                }
            }
        }
        let rename_short = short_changed && (imported_plain || same_ns || is_class_file);
        if rename_short {
            for i in short_usages(&content, old_short) {
                let kind = if is_class_file {
                    ReferenceKind::Declaration
                } else {
                    ReferenceKind::Usage
                };
                edits.push((i, i + old_short.len(), new_short.to_string(), kind));
            }
        }
        // Same-namespace users of a class that moved to another namespace need an import.
        if ns_changed
            && same_ns
            && !is_class_file
            && !imported_plain
            && !short_usages(&content, old_short).is_empty()
        {
            if let Some((_, _, _, stmt_end)) = &file_ns {
                edits.push((
                    *stmt_end,
                    *stmt_end,
                    format!("\nuse {};", class.new_fqn),
                    ReferenceKind::Import,
                ));
            }
        }
        push_all(ctx, &new_file, &content, edits);
    }
    if ns_changed {
        ctx.note(PlanNote::PhpNamespaceChanged(class.new_fqn.clone()));
    }
}

fn push_all(
    ctx: &mut Ctx,
    path: &str,
    content: &Rc<String>,
    edits: Vec<(usize, usize, String, ReferenceKind)>,
) {
    for (s, e, text, kind) in edits {
        ctx.out.push(path, content, s, e, text, kind);
    }
}
