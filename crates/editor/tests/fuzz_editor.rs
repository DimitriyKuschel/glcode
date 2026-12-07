//! Deterministic robustness fuzzing for the editor model.
//!
//! Highlighting, folding, outline and Markdown formatting run on every keystroke inside GTK
//! callbacks, where a panic aborts the whole IDE. Feed them random code-ish text full of
//! multi-byte characters (Cyrillic, CJK, emoji, NBSP) and unterminated constructs.

use glcode_editor::{
    apply_markdown_format, compute_folds, highlight::lex_line, CursorSet, EditorDocument,
    EditorLanguage, LineLexState, MdFormatAction, Selection,
};

const FRAGMENTS: &[&str] = &[
    "fn ",
    "func ",
    "impl<'a> ",
    "&'a str",
    "'",
    "\"",
    "`",
    "\\",
    "\\é",
    "/*",
    "*/",
    "//",
    "#",
    "{",
    "}",
    "(",
    ")",
    "[",
    "]",
    "<",
    ">",
    "**",
    "*",
    "_",
    "~~",
    "\n",
    "\r\n",
    "\t",
    " ",
    "привет",
    "мир",
    "😀",
    "中文",
    "é",
    "\u{a0}",
    "\u{3000}",
    "$$",
    "<<<EOT\n",
    "\"\"\"",
    "r#\"",
    "<div>",
    "</div>",
    "<!--",
    "-->",
    "---\n",
    "# ",
    "- [ ] ",
    "1. ",
    "> ",
    "```",
    "|a|b|\n",
    "SELECT ",
    "'it''s'",
    "$x",
    "${",
    "}}",
    "=>",
    "->",
    "::",
    ";",
    ",",
    "class ",
    "def ",
];

const LANGS: &[EditorLanguage] = &[
    EditorLanguage::Go,
    EditorLanguage::Rust,
    EditorLanguage::TypeScript,
    EditorLanguage::JavaScript,
    EditorLanguage::Python,
    EditorLanguage::Php,
    EditorLanguage::Html,
    EditorLanguage::Css,
    EditorLanguage::Java,
    EditorLanguage::Json,
    EditorLanguage::Yaml,
    EditorLanguage::Toml,
    EditorLanguage::Sql,
    EditorLanguage::Markdown,
    EditorLanguage::Dockerfile,
    EditorLanguage::Shell,
    EditorLanguage::Http,
    EditorLanguage::Regex,
    EditorLanguage::PlainText,
];

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn random_text(rng: &mut Rng) -> String {
    let mut s = String::new();
    for _ in 0..1 + rng.below(30) {
        s.push_str(FRAGMENTS[rng.below(FRAGMENTS.len())]);
    }
    s
}

#[test]
fn highlighting_folding_and_outline_never_panic() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    for iter in 0..6_000 {
        let text = random_text(&mut rng);
        let lang = LANGS[rng.below(LANGS.len())];
        let r = std::panic::catch_unwind(|| {
            let mut state = LineLexState::Normal;
            for line in text.split('\n') {
                let (spans, next) = lex_line(line, lang, state);
                for sp in &spans {
                    let _ = &line[sp.start..sp.end];
                }
                state = next;
            }
            let _ = compute_folds(&text, lang);
            let doc = EditorDocument::from_text(&text, lang);
            let _ = doc.outline();
            let _ = doc.breadcrumbs();
        });
        if r.is_err() {
            panic!("panicked (iteration {iter}) for {lang:?} on {text:?}");
        }
    }
}

#[test]
fn markdown_formatting_and_tab_expansion_never_panic() {
    let actions = [
        MdFormatAction::Bold,
        MdFormatAction::Italic,
        MdFormatAction::Strikethrough,
        MdFormatAction::InlineCode,
        MdFormatAction::Heading(2),
        MdFormatAction::BulletList,
        MdFormatAction::NumberedList,
        MdFormatAction::TaskList,
        MdFormatAction::Blockquote,
        MdFormatAction::CodeBlock,
        MdFormatAction::Link,
        MdFormatAction::Image,
        MdFormatAction::Table,
        MdFormatAction::HorizontalRule,
        MdFormatAction::Paragraph,
    ];
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    for iter in 0..6_000 {
        let text = random_text(&mut rng);
        let a = rng.below(text.len() + 2);
        let b = rng.below(text.len() + 2);
        let action = actions[rng.below(actions.len())];
        let lang = LANGS[rng.below(LANGS.len())];
        let r = std::panic::catch_unwind(|| {
            let _ = apply_markdown_format(&text, a, b, action);
            let mut doc = EditorDocument::from_text(&text, lang);
            let mut caret = a.min(text.len());
            while !text.is_char_boundary(caret) {
                caret -= 1;
            }
            doc.cursors = CursorSet::from_selections(vec![Selection::new(caret, caret)]);
            let _ = doc.expand_live_template_or_emmet(1);
            let _ = doc.insert_text("x", 2);
            let _ = doc.delete_backward(3);
            let _ = doc.undo();
        });
        if r.is_err() {
            panic!("panicked (iteration {iter}) {action:?} [{a},{b}] for {lang:?} on {text:?}");
        }
    }
}
