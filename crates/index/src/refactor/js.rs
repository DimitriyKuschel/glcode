//! TypeScript / JavaScript module specifiers and CSS / HTML / Markdown relative references.

use std::cmp::Reverse;
use std::sync::OnceLock;

use regex::Regex;

use super::{dir_of, join, normalize, relative_spec, stem_of, strip_dir, Ctx, ReferenceKind};

const JS_EXTS: &[&str] = &[
    "ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts", "vue", "svelte", "astro",
];
const RESOLVE_EXTS: &[&str] = &[
    "ts", "tsx", "d.ts", "js", "jsx", "mjs", "cjs", "mts", "cts", "vue", "svelte", "json",
];
const INDEX_FILES: &[&str] = &[
    "index.ts",
    "index.tsx",
    "index.js",
    "index.jsx",
    "index.mjs",
    "index.cjs",
];
const WEB_EXTS: &[&str] = &[
    "css", "scss", "sass", "less", "html", "htm", "md", "mdx", "vue", "svelte",
];

fn js_regexes() -> &'static [Regex; 2] {
    static RE: OnceLock<[Regex; 2]> = OnceLock::new();
    RE.get_or_init(|| {
        [
            Regex::new(r#"\b(?:from|import)\s*['"]([^'"\n]+)['"]"#).expect("js import regex"),
            Regex::new(
                r#"\b(?:import|require|require\.resolve|jest\.mock|jest\.requireActual|vi\.mock|vi\.importActual)\s*\(\s*['"]([^'"\n]+)['"]"#,
            )
            .expect("js call regex"),
        ]
    })
}

fn web_regexes() -> &'static [Regex; 4] {
    static RE: OnceLock<[Regex; 4]> = OnceLock::new();
    RE.get_or_init(|| {
        [
            Regex::new(r#"@import\s+(?:url\(\s*)?['"]([^'"\n]+)['"]"#).expect("css import regex"),
            Regex::new(r#"url\(\s*['"]?([^'"\)\s]+)['"]?\s*\)"#).expect("css url regex"),
            Regex::new(r#"\b(?:src|href)\s*=\s*['"]([^'"\n]+)['"]"#).expect("html attr regex"),
            Regex::new(r#"\]\(\s*<?([^)\s>]+)>?"#).expect("markdown link regex"),
        ]
    })
}

/// How a specifier was written, so the rewritten one keeps the same style.
#[derive(Debug, Clone, PartialEq)]
enum Style {
    /// Full file name (`./logo.svg`, `./util.js` for a real `.js` file).
    Exact,
    /// Extension omitted (`./util`).
    NoExt,
    /// TS ESM style: `./util.js` pointing at `util.ts`.
    JsExt(String),
    /// Directory import resolved through its `index` file.
    Dir,
}

enum SpecBase {
    Relative,
    Alias { prefix: String, dir: String },
    BaseUrl(String),
}

#[derive(Default)]
struct TsAliases {
    /// (`@/`, `src`) pairs from `compilerOptions.paths` wildcard patterns.
    wildcard: Vec<(String, String)>,
    base_url: Option<String>,
}

impl TsAliases {
    fn resolve(&self, spec: &str) -> Option<(String, SpecBase)> {
        for (prefix, dir) in &self.wildcard {
            if let Some(rest) = spec.strip_prefix(prefix.as_str()) {
                let path = normalize(&join(dir, rest))?;
                return Some((
                    path,
                    SpecBase::Alias {
                        prefix: prefix.clone(),
                        dir: dir.clone(),
                    },
                ));
            }
        }
        let base = self.base_url.as_ref()?;
        normalize(&join(base, spec)).map(|p| (p, SpecBase::BaseUrl(base.clone())))
    }
}

/// Strips `//` and `/* */` comments and trailing commas from JSON-with-comments.
pub(crate) fn strip_jsonc(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut no_comments = String::with_capacity(src.len());
    let mut i = 0;
    let mut in_str = false;
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            no_comments.push(c);
            if c == '\\' && i + 1 < chars.len() {
                no_comments.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
        } else if c == '"' {
            in_str = true;
            no_comments.push(c);
            i += 1;
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
        } else {
            no_comments.push(c);
            i += 1;
        }
    }
    // Trailing commas.
    let chars: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let mut in_str = false;
    for (idx, &c) in chars.iter().enumerate() {
        if in_str {
            out.push(c);
            if c == '"' && (idx == 0 || chars[idx - 1] != '\\') {
                in_str = false;
            }
            continue;
        }
        if c == '"' {
            in_str = true;
        }
        if c == ',' {
            let next = chars[idx + 1..].iter().find(|ch| !ch.is_whitespace());
            if matches!(next, Some('}') | Some(']')) {
                continue;
            }
        }
        out.push(c);
    }
    out
}

fn load_aliases(ctx: &mut Ctx) -> TsAliases {
    for name in ["tsconfig.json", "jsconfig.json"] {
        if !ctx.has(name) {
            continue;
        }
        let Some(raw) = ctx.content(name) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&strip_jsonc(&raw)) else {
            continue;
        };
        let opts = &v["compilerOptions"];
        let base_url = opts["baseUrl"].as_str().and_then(normalize);
        let mut aliases = TsAliases::default();
        if let Some(paths) = opts["paths"].as_object() {
            let base_dir = base_url.clone().unwrap_or_default();
            for (pattern, targets) in paths {
                let Some(target) = targets
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|t| t.as_str())
                else {
                    continue;
                };
                let (Some(prefix), Some(target_dir)) =
                    (pattern.strip_suffix('*'), target.strip_suffix('*'))
                else {
                    continue;
                };
                if prefix.is_empty() {
                    continue;
                }
                if let Some(dir) = normalize(&join(&base_dir, target_dir)) {
                    aliases.wildcard.push((prefix.to_string(), dir));
                }
            }
        }
        aliases.wildcard.sort_by_key(|(p, _)| Reverse(p.len()));
        aliases.base_url = base_url;
        return aliases;
    }
    TsAliases::default()
}

fn resolve(base: &str, ctx: &Ctx) -> Option<(String, Style)> {
    if !base.is_empty() {
        if ctx.has(base) {
            return Some((base.to_string(), Style::Exact));
        }
        for ext in RESOLVE_EXTS {
            let c = format!("{base}.{ext}");
            if ctx.has(&c) {
                return Some((c, Style::NoExt));
            }
        }
        if let Some((stem, ext)) = base.rsplit_once('.') {
            let ts: &[&str] = match ext {
                "js" => &["ts", "tsx"],
                "jsx" => &["tsx"],
                "mjs" => &["mts"],
                "cjs" => &["cts"],
                _ => &[],
            };
            for t in ts {
                let c = format!("{stem}.{t}");
                if ctx.has(&c) {
                    return Some((c, Style::JsExt(ext.to_string())));
                }
            }
        }
    }
    for idx in INDEX_FILES {
        let c = join(base, idx);
        if ctx.has(&c) {
            return Some((c, Style::Dir));
        }
    }
    None
}

fn strip_js_ext(p: &str) -> &str {
    if let Some(s) = p.strip_suffix(".d.ts") {
        return s;
    }
    match p.rsplit_once('.') {
        Some((s, e))
            if RESOLVE_EXTS.contains(&e)
                && !e.contains('/')
                && !s.is_empty()
                && !s.ends_with('/') =>
        {
            s
        }
        _ => p,
    }
}

fn spec_path(new_target: &str, style: &Style) -> String {
    match style {
        Style::Exact => new_target.to_string(),
        Style::NoExt => strip_js_ext(new_target).to_string(),
        Style::JsExt(written) => format!("{}.{written}", strip_js_ext(new_target)),
        Style::Dir => {
            if stem_of(new_target) == "index" {
                dir_of(new_target).to_string()
            } else {
                strip_js_ext(new_target).to_string()
            }
        }
    }
}

fn rewrite_spec(
    ctx: &Ctx,
    aliases: &TsAliases,
    importer: &str,
    new_importer: &str,
    spec: &str,
) -> Option<String> {
    let relative = spec == "." || spec == ".." || spec.starts_with("./") || spec.starts_with("../");
    let (base, how) = if relative {
        (
            normalize(&join(dir_of(importer), spec))?,
            SpecBase::Relative,
        )
    } else {
        aliases.resolve(spec)?
    };
    let (target, style) = resolve(&base, ctx)?;
    let new_target = ctx.mapper.map(&target);
    let importer_moved = new_importer != importer;
    if new_target == target && !(importer_moved && matches!(how, SpecBase::Relative)) {
        return None;
    }
    let path = spec_path(&new_target, &style);
    let new_spec = match how {
        SpecBase::Relative => relative_spec(dir_of(new_importer), &path),
        SpecBase::Alias { prefix, dir } => match strip_dir(&path, &dir) {
            Some(rest) if !rest.is_empty() => format!("{prefix}{rest}"),
            _ => relative_spec(dir_of(new_importer), &path),
        },
        SpecBase::BaseUrl(base) => match strip_dir(&path, &base) {
            Some(rest) if !rest.is_empty() => rest.to_string(),
            _ => relative_spec(dir_of(new_importer), &path),
        },
    };
    (new_spec != spec).then_some(new_spec)
}

pub(super) fn plan_js(ctx: &mut Ctx) {
    let importers = ctx.files_with_ext(JS_EXTS);
    if importers.is_empty() {
        return;
    }
    let aliases = load_aliases(ctx);
    for importer in importers {
        let Some(content) = ctx.content(&importer) else {
            continue;
        };
        let new_importer = ctx.mapper.map(&importer);
        let mut found = Vec::new();
        for re in js_regexes() {
            for cap in re.captures_iter(&content) {
                let Some(m) = cap.get(1) else { continue };
                if let Some(spec) =
                    rewrite_spec(ctx, &aliases, &importer, &new_importer, m.as_str())
                {
                    found.push((m.start(), m.end(), spec));
                }
            }
        }
        for (s, e, spec) in found {
            ctx.out
                .push(&new_importer, &content, s, e, spec, ReferenceKind::Import);
        }
    }
}

fn is_relative_web_ref(spec: &str) -> bool {
    !(spec.is_empty()
        || spec.contains("://")
        || spec.contains("${")
        || spec.contains("{{")
        || spec.contains("<%")
        || spec.starts_with(['/', '#', '~', '@', '$'])
        || spec.starts_with("data:")
        || spec.starts_with("mailto:")
        || spec.starts_with("javascript:")
        || spec.starts_with("tel:"))
}

pub(super) fn plan_web(ctx: &mut Ctx) {
    for doc in ctx.files_with_ext(WEB_EXTS) {
        let Some(content) = ctx.content(&doc) else {
            continue;
        };
        let new_doc = ctx.mapper.map(&doc);
        let doc_moved = new_doc != doc;
        let mut found = Vec::new();
        for re in web_regexes() {
            for cap in re.captures_iter(&content) {
                let Some(m) = cap.get(1) else { continue };
                let spec = m.as_str();
                if !is_relative_web_ref(spec) {
                    continue;
                }
                let cut = spec.find(['?', '#']).unwrap_or(spec.len());
                let (path, suffix) = spec.split_at(cut);
                let Some(target) = normalize(&join(dir_of(&doc), path)) else {
                    continue;
                };
                if target.is_empty() || !(ctx.has(&target) || ctx.is_dir(&target)) {
                    continue;
                }
                let new_target = ctx.mapper.map(&target);
                if new_target == target && !doc_moved {
                    continue;
                }
                let mut new_spec = relative_spec(dir_of(&new_doc), &new_target);
                if !path.starts_with("./") && !path.starts_with("../") {
                    if let Some(s) = new_spec.strip_prefix("./") {
                        new_spec = s.to_string();
                    }
                }
                new_spec.push_str(suffix);
                if new_spec != spec {
                    found.push((m.start(), m.end(), new_spec));
                }
            }
        }
        for (s, e, spec) in found {
            ctx.out
                .push(&new_doc, &content, s, e, spec, ReferenceKind::Path);
        }
    }
}
