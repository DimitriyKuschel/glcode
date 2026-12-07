//! Deterministic robustness fuzzing for the lexical extractors.
//!
//! Indexing runs on every file of a project (inside rayon, without `catch_unwind`), so a
//! single panic on odd input — non-ASCII text after a backslash, an unterminated literal while
//! the user is typing — takes the whole IDE down on every open of that project. These tests
//! feed random mixes of code fragments, multi-byte characters and broken syntax to every
//! extractor and fail with the offending input if anything panics.

use glcode_index::frameworks::extract_framework_info;
use glcode_index::symbols::extract_file;

const FRAGMENTS: &[&str] = &[
    "package main\n",
    "func ",
    "TestX",
    "(t *testing.T) {",
    "t.Run(",
    "tc.name",
    ", func(t *testing.T) {",
    "tests := []struct{ name string }{",
    "map[string]struct{}{",
    "{",
    "}",
    "(",
    ")",
    "[",
    "]",
    "\"",
    "'",
    "`",
    "\\",
    "\\é",
    "\"C:\\Übersicht\"",
    "'\\ж'",
    "/*",
    "*/",
    "//",
    "#",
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
    "fn ",
    "pub ",
    "impl<'a> ",
    "&'a str",
    "class ",
    "def ",
    "function ",
    "<?php ",
    "$x",
    "Route::get('/a', ",
    "@GetMapping(\"/x\")",
    "@app.get(\"/y\")",
    "router.HandleFunc(\"/z\", h)",
    "export default ",
    "=>",
    "#[",
    "\"\"\"",
    "'''",
    "r#\"",
    "\"#",
    "$$",
    "<<<EOT\n",
    "EOT;",
    "{{",
    "}}",
    "${",
    "//go:build",
    ";",
    ",",
    ":",
];

const PATHS: &[&str] = &[
    "main.go",
    "main_test.go",
    "lib.rs",
    "app.ts",
    "page.tsx",
    "app.js",
    "views.py",
    "urls.py",
    "index.php",
    "routes/web.php",
    "App.java",
    "Main.kt",
    "README.md",
    "app/api/users/route.ts",
    "src/routes/+page.svelte",
    "server/api/x.ts",
    "config/Routes.php",
    "unknown.xyz",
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
        (self.next() % n as u64) as usize
    }
}

fn random_source(rng: &mut Rng) -> String {
    let n = 1 + rng.below(40);
    let mut s = String::new();
    for _ in 0..n {
        s.push_str(FRAGMENTS[rng.below(FRAGMENTS.len())]);
    }
    s
}

#[test]
fn extractors_never_panic_on_random_input() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for iter in 0..20_000 {
        let src = random_source(&mut rng);
        let path = PATHS[rng.below(PATHS.len())];
        let result = std::panic::catch_unwind(|| {
            let _ = extract_file(1, path, &src);
            let _ = extract_framework_info(path, &src);
        });
        if result.is_err() {
            panic!("extractor panicked (iteration {iter}) for {path} on input:\n{src:?}");
        }
    }
}

#[test]
fn known_crashers_are_fixed() {
    let cases = [
        ("a.go", "package a\nvar s = \"\\é\"\n"),
        ("a.go", "package a\nvar s = \"C:\\Übersicht\"\n"),
        (
            "a_test.go",
            "package a\nfunc TestX(t *testing.T) {\n\ttests := []struct{ name string }{\n{\n",
        ),
        (
            "a_test.go",
            "package a\nfunc TestX(t *testing.T) {\nfor _, tc := range tests { t.Run(tc.name, nil) }\ntests := map[string]struct{}{\n",
        ),
    ];
    for (path, src) in cases {
        let _ = extract_file(1, path, src);
    }
}
