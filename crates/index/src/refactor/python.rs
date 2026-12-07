//! Python: `import a.b`, `from a.b import c`, relative `from .b import c`, plus usages of the
//! module name bound by the import (`a.b.f()`, `c.f()`).

use std::cmp::Reverse;
use std::rc::Rc;
use std::sync::OnceLock;

use regex::Regex;

use super::{ext_of, file_name, is_word_byte, Ctx, PathMove, PlanNote, ReferenceKind};

fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c == '_' || c.is_alphabetic())
        && chars.all(|c| c == '_' || c.is_alphanumeric())
}

/// Dotted module name of a `.py` file or package directory (`src/` layout aware).
fn module_of(ctx: &Ctx, path: &str, is_dir: bool) -> Option<String> {
    let rel = match path.strip_prefix("src/") {
        Some(r) if !ctx.has("src/__init__.py") => r,
        _ => path,
    };
    let rel = if is_dir {
        rel
    } else {
        rel.strip_suffix(".py")?
    };
    let mut module = rel.replace('/', ".");
    if module == "__init__" {
        return None;
    }
    if let Some(pkg) = module.strip_suffix(".__init__") {
        module = pkg.to_string();
    }
    (!module.is_empty() && module.split('.').all(is_ident)).then_some(module)
}

fn package_of(module: &str, is_init: bool) -> Vec<String> {
    let mut parts: Vec<String> = module.split('.').map(str::to_string).collect();
    if !is_init {
        parts.pop();
    }
    parts
}

fn remap(mods: &[(String, String)], module: &str) -> Option<String> {
    for (old, new) in mods {
        if module == old {
            return Some(new.clone());
        }
        if let Some(rest) = module
            .strip_prefix(old.as_str())
            .filter(|r| r.starts_with('.'))
        {
            return Some(format!("{new}{rest}"));
        }
    }
    None
}

/// Relative form of `target` as seen from package `pkg` (absolute if they share no root).
fn relative_module(pkg: &[String], target: &str) -> String {
    let t: Vec<&str> = target.split('.').collect();
    let common = pkg
        .iter()
        .zip(t.iter())
        .take_while(|(a, b)| a.as_str() == **b)
        .count();
    if common == 0 {
        return target.to_string();
    }
    format!(
        "{}{}",
        ".".repeat(pkg.len() - common + 1),
        t[common..].join(".")
    )
}

fn regexes() -> &'static (Regex, Regex, Regex, Regex) {
    static RE: OnceLock<(Regex, Regex, Regex, Regex)> = OnceLock::new();
    RE.get_or_init(|| {
        (
            Regex::new(r"^[ \t]*from[ \t]+(\.*)([A-Za-z_][\w.]*)?[ \t]+import[ \t]+(.*)$")
                .expect("py from regex"),
            Regex::new(r"^[ \t]*import[ \t]+(.+)$").expect("py import regex"),
            Regex::new(r"([A-Za-z_]\w*)(?:[ \t]+as[ \t]+([A-Za-z_]\w*))?").expect("py name regex"),
            Regex::new(r"([A-Za-z_][\w.]*)(?:[ \t]+as[ \t]+([A-Za-z_]\w*))?")
                .expect("py dotted regex"),
        )
    })
}

/// Occurrences of `name` (identifier or dotted path) outside import statements.
fn usages(content: &str, name: &str, skip: &[(usize, usize)]) -> Vec<usize> {
    let bytes = content.as_bytes();
    content
        .match_indices(name)
        .map(|(i, _)| i)
        .filter(|&i| {
            let before_ok = i == 0 || !(is_word_byte(bytes[i - 1]) || bytes[i - 1] == b'.');
            let end = i + name.len();
            let after_ok = end >= bytes.len() || !is_word_byte(bytes[end]);
            before_ok && after_ok && !skip.iter().any(|&(s, e)| i >= s && i < e)
        })
        .collect()
}

struct Found {
    edits: Vec<(usize, usize, String, ReferenceKind)>,
    renames: Vec<(String, String)>,
}

pub(super) fn plan_python(ctx: &mut Ctx, moves: &[PathMove]) {
    let mut mods: Vec<(String, String)> = Vec::new();
    for m in moves {
        let pair = if m.is_dir {
            if !ctx.has_files_with_ext_under(&m.old, &["py"]) {
                continue;
            }
            (module_of(ctx, &m.old, true), module_of(ctx, &m.new, true))
        } else if ext_of(&m.old) == "py" && file_name(&m.old) != "__init__.py" {
            (module_of(ctx, &m.old, false), module_of(ctx, &m.new, false))
        } else {
            continue;
        };
        if let (Some(old), Some(new)) = pair {
            if old != new {
                mods.push((old, new));
            }
        }
    }
    if mods.is_empty() {
        return;
    }
    mods.sort_by_key(|(old, _)| Reverse(old.len()));

    for file in ctx.files_with_ext(&["py", "pyi"]) {
        let Some(content) = ctx.content(&file) else {
            continue;
        };
        let new_file = ctx.mapper.map(&file);
        let is_init = file_name(&file) == "__init__.py";
        let pkg_old = module_of(ctx, &file, false).map(|m| package_of(&m, is_init));
        let pkg_new = module_of(ctx, &new_file, false).map(|m| package_of(&m, is_init));
        let mut found = Found {
            edits: Vec::new(),
            renames: Vec::new(),
        };
        let mut import_ranges = Vec::new();
        let mut offset = 0;
        for raw in content.split_inclusive('\n') {
            let ls = offset;
            offset += raw.len();
            let line = raw.trim_end_matches(['\n', '\r']);
            if let Some(c) = regexes().0.captures(line) {
                import_ranges.push((ls, ls + line.len()));
                from_import(
                    ctx,
                    &mods,
                    &c,
                    ls,
                    pkg_old.as_deref(),
                    pkg_new.as_deref(),
                    &new_file,
                    &mut found,
                );
            } else if let Some(c) = regexes().1.captures(line) {
                import_ranges.push((ls, ls + line.len()));
                plain_import(&mods, &c, ls, &mut found);
            }
        }
        for (old, new) in std::mem::take(&mut found.renames) {
            for i in usages(&content, &old, &import_ranges) {
                found
                    .edits
                    .push((i, i + old.len(), new.clone(), ReferenceKind::Usage));
            }
        }
        push_all(ctx, &new_file, &content, found.edits);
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

fn names_of(c: &regex::Captures, group: usize, ls: usize) -> Vec<(usize, usize, String, bool)> {
    let Some(m) = c.get(group) else {
        return Vec::new();
    };
    let text = m.as_str();
    let text = &text[..text.find('#').unwrap_or(text.len())];
    regexes()
        .2
        .captures_iter(text)
        .filter_map(|n| {
            let name = n.get(1)?;
            Some((
                ls + m.start() + name.start(),
                ls + m.start() + name.end(),
                name.as_str().to_string(),
                n.get(2).is_some(),
            ))
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn from_import(
    ctx: &mut Ctx,
    mods: &[(String, String)],
    c: &regex::Captures,
    ls: usize,
    pkg_old: Option<&[String]>,
    pkg_new: Option<&[String]>,
    new_file: &str,
    found: &mut Found,
) {
    let dots_m = c.get(1);
    let dots = dots_m.map(|m| m.as_str().len()).unwrap_or(0);
    let module_m = c.get(2);
    let module = module_m.map(|m| m.as_str()).unwrap_or("");
    let names = names_of(c, 3, ls);

    let (target, new_target) = if dots == 0 {
        if module.is_empty() {
            return;
        }
        if let (Some(nm), Some(mm)) = (remap(mods, module), module_m) {
            found
                .edits
                .push((ls + mm.start(), ls + mm.end(), nm, ReferenceKind::Import));
            return;
        }
        (module.to_string(), module.to_string())
    } else {
        let Some(pkg) = pkg_old else { return };
        if dots - 1 > pkg.len() {
            return;
        }
        let mut parts: Vec<String> = pkg[..pkg.len() - (dots - 1)].to_vec();
        if !module.is_empty() {
            parts.extend(module.split('.').map(str::to_string));
        }
        let target = parts.join(".");
        if target.is_empty() {
            return;
        }
        let new_target = remap(mods, &target).unwrap_or_else(|| target.clone());
        if let Some(np) = pkg_new {
            if new_target != target || np != pkg {
                let text = relative_module(np, &new_target);
                let start = ls + dots_m.map(|m| m.start()).unwrap_or(0);
                let end = ls + module_m.or(dots_m).map(|m| m.end()).unwrap_or(0);
                found.edits.push((start, end, text, ReferenceKind::Import));
            }
        }
        (target, new_target)
    };

    // Submodules imported by name: `from pkg import users`.
    for (ns, ne, name, aliased) in &names {
        let Some(new_full) = remap(mods, &format!("{target}.{name}")) else {
            continue;
        };
        let (new_parent, new_name) = new_full.rsplit_once('.').unwrap_or(("", new_full.as_str()));
        if new_parent == new_target {
            if new_name != name {
                found
                    .edits
                    .push((*ns, *ne, new_name.to_string(), ReferenceKind::Import));
                if !aliased {
                    found.renames.push((name.clone(), new_name.to_string()));
                }
            }
        } else if names.len() == 1 && dots == 0 && !new_parent.is_empty() {
            if let Some(mm) = module_m {
                found.edits.push((
                    ls + mm.start(),
                    ls + mm.end(),
                    new_parent.to_string(),
                    ReferenceKind::Import,
                ));
            }
            if new_name != name {
                found
                    .edits
                    .push((*ns, *ne, new_name.to_string(), ReferenceKind::Import));
                if !aliased {
                    found.renames.push((name.clone(), new_name.to_string()));
                }
            }
        } else {
            ctx.note(PlanNote::PythonMultiNameImport(new_file.to_string()));
        }
    }
}

fn plain_import(mods: &[(String, String)], c: &regex::Captures, ls: usize, found: &mut Found) {
    let Some(m) = c.get(1) else { return };
    let text = m.as_str();
    let text = &text[..text.find('#').unwrap_or(text.len())];
    for item in regexes().3.captures_iter(text) {
        let Some(d) = item.get(1) else { continue };
        let dotted = d.as_str();
        if let Some(new) = remap(mods, dotted) {
            found.edits.push((
                ls + m.start() + d.start(),
                ls + m.start() + d.end(),
                new.clone(),
                ReferenceKind::Import,
            ));
            if item.get(2).is_none() {
                found.renames.push((dotted.to_string(), new));
            }
        }
    }
}
