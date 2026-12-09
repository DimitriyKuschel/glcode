use std::collections::BTreeMap;

use super::code_actions::*;
use super::imports::{format_code_builtin, optimize_imports_text};
use super::ProjectSnapshot;

fn apply(files: &BTreeMap<String, String>, plan: &RefactorPlan) -> BTreeMap<String, String> {
    let mut out = files.clone();
    let mut by_file: BTreeMap<String, Vec<&super::ReferenceEdit>> = BTreeMap::new();
    for e in &plan.edits {
        by_file.entry(e.rel_path.clone()).or_default().push(e);
    }
    for (rel, mut edits) in by_file {
        edits.sort_by_key(|e| std::cmp::Reverse(e.start));
        let txt = out.entry(rel).or_default();
        for e in edits {
            assert_eq!(&txt[e.start..e.end], e.old_text);
            txt.replace_range(e.start..e.end, &e.new_text);
        }
    }
    for f in &plan.created_files {
        out.insert(f.rel_path.clone(), f.content.clone());
    }
    for del in &plan.deleted_files {
        out.remove(del);
    }
    out
}

fn with_snapshot<R>(
    files: &BTreeMap<String, String>,
    f: impl FnOnce(&ProjectSnapshot<'_>) -> R,
) -> R {
    let names: Vec<String> = files.keys().cloned().collect();
    let read = |p: &str| files.get(p).cloned();
    let snap = ProjectSnapshot {
        files: &names,
        read: &read,
        go_modules: &[],
    };
    f(&snap)
}

fn map_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).into(), (*v).into()))
        .collect()
}

#[test]
fn rename_symbol_across_files_and_local_scope_all_languages() {
    // Go cross-file rename skips comments/strings; local variable rename stays in function.
    let files = map_of(&[
        (
            "auth/service.go",
            "package auth\n// IssueToken comment\nfunc IssueToken(user string) string {\n\tmsg := \"IssueToken\"\n\treturn user + msg\n}\n",
        ),
        (
            "cmd/main.go",
            "package main\nfunc main() {\n\t_ = auth.IssueToken(\"alice\")\n}\n",
        ),
    ]);

    let off = files["auth/service.go"].find("func IssueToken").unwrap() + 6;
    let plan = with_snapshot(&files, |s| {
        plan_rename_symbol(s, "auth/service.go", off, "CreateToken")
    })
    .unwrap();
    let res = apply(&files, &plan);
    assert!(res["auth/service.go"].contains("func CreateToken"));
    assert!(res["auth/service.go"].contains("// IssueToken comment"));
    assert!(res["auth/service.go"].contains("\"IssueToken\""));
    assert!(res["cmd/main.go"].contains("auth.CreateToken(\"alice\")"));

    // PHP $variable rename inside method stays local and ensures `$` prefix.
    let php_files = map_of(&[(
        "src/Order.php",
        "<?php\nclass Order {\n    public function total(int $price): int {\n        $sum = $price * 2;\n        return $sum;\n    }\n    public function other(): int {\n        $sum = 0;\n        return $sum;\n    }\n}\n",
    )]);
    let sum_off = php_files["src/Order.php"].find("$sum = $price").unwrap() + 1;
    let plan = with_snapshot(&php_files, |s| {
        plan_rename_symbol(s, "src/Order.php", sum_off, "totalSum")
    })
    .unwrap();
    let res = apply(&php_files, &plan);
    assert!(res["src/Order.php"].contains("$totalSum = $price * 2;\n        return $totalSum;"));
    assert!(res["src/Order.php"].contains("$sum = 0;\n        return $sum;"));
}

#[test]
fn change_signature_reorders_adds_renames_and_updates_call_sites() {
    let files = map_of(&[
        (
            "src/math.ts",
            "export function compute(a: number, b: number): number {\n  return a - b;\n}\n",
        ),
        (
            "src/app.ts",
            "import { compute } from './math';\nconst x = compute(10, 3);\nconst y = compute(a + 1, b * 2);\n",
        ),
    ]);

    let off = files["src/math.ts"].find("compute(").unwrap() + 1;
    let sig = parse_signature_at(&files["src/math.ts"], "src/math.ts", off).unwrap();
    assert_eq!(sig.params.len(), 2);

    // Swap parameters, rename `a` -> `left`, add `scale: number = 1`, rename func -> `calcDiff`.
    let spec = ChangeSignatureSpec {
        new_name: "calcDiff".into(),
        params: vec![
            SignatureParam {
                orig_index: Some(1),
                name: "b".into(),
                param_type: "number".into(),
                default_value: String::new(),
            },
            SignatureParam {
                orig_index: Some(0),
                name: "left".into(),
                param_type: "number".into(),
                default_value: String::new(),
            },
            SignatureParam {
                orig_index: None,
                name: "scale".into(),
                param_type: "number".into(),
                default_value: "1".into(),
            },
        ],
        new_return_type: "number".into(),
    };

    let plan = with_snapshot(&files, |s| {
        plan_change_signature(s, "src/math.ts", off, &spec)
    })
    .unwrap();
    let res = apply(&files, &plan);
    assert!(res["src/math.ts"]
        .contains("export function calcDiff(b: number, left: number, scale: number = 1): number"));
    assert!(res["src/math.ts"].contains("return left - b;"));
    assert!(res["src/app.ts"].contains("calcDiff(3, 10, 1)"));
    assert!(res["src/app.ts"].contains("calcDiff(b * 2, a + 1, 1)"));
}

#[test]
fn extract_variable_constant_method_parameter_field_and_interface() {
    // 1. Extract Variable (replace all) in Rust
    let rs = "fn run(x: i32) -> i32 {\n    let a = (x + 1) * 2;\n    let b = (x + 1) * 2 + 5;\n    a + b\n}\n";
    let s = rs.find("(x + 1) * 2").unwrap();
    let e = s + "(x + 1) * 2".len();
    let plan = plan_extract_variable(rs, "src/lib.rs", s, e, "doubled", true).unwrap();
    let res = apply(&BTreeMap::from([("src/lib.rs".into(), rs.into())]), &plan);
    assert!(res["src/lib.rs"]
        .contains("let doubled = (x + 1) * 2;\n    let a = doubled;\n    let b = doubled + 5;"));

    // 2. Extract Constant in Python
    let py = "import os\n\ndef greet():\n    return \"hello\"\n";
    let s = py.find("\"hello\"").unwrap();
    let plan = plan_extract_constant(py, "app.py", s, s + 7, "GREETING", true).unwrap();
    let res = apply(&BTreeMap::from([("app.py".into(), py.into())]), &plan);
    assert!(res["app.py"].contains("GREETING = \"hello\""));
    assert!(res["app.py"].contains("return GREETING"));

    // 3. Extract Method with free-variable input & output analysis in Go
    let go = "package main\n\nfunc process(items []int) int {\n\ttotal := 0\n\tfor _, v := range items {\n\t\ttotal += v\n\t}\n\treturn total\n}\n";
    let s = go.find("\ttotal := 0").unwrap();
    let e = go.find("\n\treturn total").unwrap();
    let plan = plan_extract_method(go, "main.go", s, e, "sumItems").unwrap();
    let res = apply(&BTreeMap::from([("main.go".into(), go.into())]), &plan);
    assert!(res["main.go"].contains("total := sumItems(items)"));
    assert!(res["main.go"].contains("func sumItems(items []int)"));

    // 4. Extract Parameter updating call site across files (Python)
    let py_files = map_of(&[
        ("svc.py", "def compute(x: int) -> int:\n    return x * 42\n"),
        ("caller.py", "res = compute(5)\n"),
    ]);
    let s = py_files["svc.py"].find("42").unwrap();
    let plan = with_snapshot(&py_files, |snap| {
        plan_extract_parameter(snap, "svc.py", s, s + 2, "factor", "int")
    })
    .unwrap();
    let res = apply(&py_files, &plan);
    assert!(res["svc.py"].contains("def compute(x: int, factor: int = 42)"));
    assert!(res["svc.py"].contains("return x * factor"));
    assert!(res["caller.py"].contains("compute(5, 42)"));

    // 5. Extract Field in Java
    let java = "public class Calc {\n    public int run() {\n        return 100 + 5;\n    }\n}\n";
    let s = java.find("100 + 5").unwrap();
    let plan = plan_extract_field(java, "Calc.java", s, s + 7, "baseValue", "int").unwrap();
    let res = apply(&BTreeMap::from([("Calc.java".into(), java.into())]), &plan);
    assert!(res["Calc.java"].contains("private final int baseValue = 100 + 5;"));
    assert!(res["Calc.java"].contains("return this.baseValue;"));

    // 6. Extract Interface in TypeScript
    let ts =
        "export class UserRepo {\n  findById(id: string): User {\n    return db.get(id);\n  }\n}\n";
    let off = ts.find("findById").unwrap();
    let plan = plan_extract_interface(ts, "repo.ts", off, "IUserRepo").unwrap();
    let res = apply(&BTreeMap::from([("repo.ts".into(), ts.into())]), &plan);
    assert!(
        res["repo.ts"].contains("export interface IUserRepo {\n  findById(id: string): User;\n}")
    );
}

#[test]
fn inline_safe_delete_move_invert_encapsulate_unwrap_and_imports() {
    // 1. Inline local variable
    let files = map_of(&[(
        "app.js",
        "function calc(a) {\n  const step = a + 1;\n  return step * 2;\n}\n",
    )]);
    let off = files["app.js"].find("step =").unwrap();
    let plan = with_snapshot(&files, |s| plan_inline_symbol(s, "app.js", off)).unwrap();
    let res = apply(&files, &plan);
    assert!(!res["app.js"].contains("const step"));
    assert!(res["app.js"].contains("return (a + 1) * 2;"));

    // 2. Safe Delete detects unsafe usages across files!
    let sd_files = map_of(&[
        ("a.go", "package p\nfunc Helper() int {\n\treturn 1\n}\n"),
        ("b.go", "package p\nfunc Use() int { return Helper() }\n"),
    ]);
    let off = sd_files["a.go"].find("Helper").unwrap();
    let plan = with_snapshot(&sd_files, |s| plan_safe_delete_symbol(s, "a.go", off)).unwrap();
    assert_eq!(plan.conflicts.len(), 1);
    assert_eq!(plan.conflicts[0].rel_path, "b.go");

    // 3. Move Symbol to new file + auto import in TS
    let mv_files = map_of(&[(
        "src/a.ts",
        "export function helper(x: number): number {\n  return x + 1;\n}\nexport const v = helper(2);\n",
    )]);
    let off = mv_files["src/a.ts"].find("helper").unwrap();
    let plan = with_snapshot(&mv_files, |s| {
        plan_move_symbol(s, "src/a.ts", off, "src/helper.ts")
    })
    .unwrap();
    let res = apply(&mv_files, &plan);
    assert!(res["src/helper.ts"].contains("export function helper"));
    assert!(res["src/a.ts"].contains("import { helper } from './helper';"));

    // 4. Invert Boolean & Unwrap Statement
    let js_if = "if (a == b) {\n  doWork();\n}\n";
    let inv = plan_invert_boolean(js_if, "a.js", js_if.find("==").unwrap()).unwrap();
    let inv_res = apply(&BTreeMap::from([("a.js".into(), js_if.into())]), &inv);
    assert!(inv_res["a.js"].contains("if (a != b)"));
    let unw = plan_unwrap_statement(js_if, "a.js", js_if.find("doWork").unwrap()).unwrap();
    let unw_res = apply(&BTreeMap::from([("a.js".into(), js_if.into())]), &unw);
    assert_eq!(unw_res["a.js"].trim(), "doWork();");

    // 5. Optimize Imports (Go + Rust + TS + Python + PHP + Java)
    let go_imp = "package main\n\nimport (\n\t\"unused/pkg\"\n\t\"strings\"\n\t\"fmt\"\n)\n\nfunc main() {\n\tfmt.Println(strings.ToUpper(\"hi\"))\n}\n";
    let opt = optimize_imports_text(go_imp, "main.go").unwrap();
    assert!(!opt.contains("unused/pkg"));
    assert!(opt.find("\"fmt\"").unwrap() < opt.find("\"strings\"").unwrap());

    let ts_imp = "import { used, unused } from 'lib';\nimport { z } from './local';\nconsole.log(used, z);\n";
    let opt_ts = optimize_imports_text(ts_imp, "index.ts").unwrap();
    assert!(!opt_ts.contains("unused"));
    assert!(opt_ts.contains("import { used } from 'lib';"));

    // 6. Built-in structural Reformat Code
    let messy = "func main() {\nfmt.Println(\"hi\")   \n\n\n}\n";
    let formatted = format_code_builtin(messy, "main.go", 4, false).unwrap();
    assert_eq!(formatted, "func main() {\n\tfmt.Println(\"hi\")\n}\n");

    // 7. Introduce Parameter Object, Encapsulate Fields, Pull Up / Push Down, Quick Refactors
    let go_fn =
        "package p\n\nfunc Send(host string, port int) error {\n\treturn dial(host, port)\n}\n";
    let po =
        plan_introduce_parameter_object(go_fn, "net.go", go_fn.find("Send").unwrap(), "SendParams")
            .unwrap();
    let po_res = apply(&map_of(&[("net.go", go_fn)]), &po);
    assert!(po_res["net.go"].contains("type SendParams struct"));
    assert!(po_res["net.go"].contains("func Send(params SendParams)"));
    assert!(po_res["net.go"].contains("dial(params.Host, params.Port)"));

    let ts_cls = "export class Account {\n  private balance: number = 0;\n}\n";
    let enc = plan_encapsulate_field(ts_cls, "acc.ts", ts_cls.find("balance").unwrap()).unwrap();
    let enc_res = apply(&map_of(&[("acc.ts", ts_cls)]), &enc);
    assert!(enc_res["acc.ts"].contains("getBalance(): number"));
    assert!(enc_res["acc.ts"].contains("setBalance(value: number): void"));

    let hier = map_of(&[
        (
            "base.ts",
            "export class Base {\n  id(): number {\n    return 1;\n  }\n}\n",
        ),
        (
            "child.ts",
            "export class Child extends Base {\n  greet(): string {\n    return 'hi';\n  }\n}\n",
        ),
    ]);
    let pull = with_snapshot(&hier, |s| {
        plan_pull_members_up(s, "child.ts", hier["child.ts"].find("greet").unwrap())
    })
    .unwrap();
    let pulled = apply(&hier, &pull);
    assert!(pulled["base.ts"].contains("greet(): string"));
    assert!(!pulled["child.ts"].contains("greet(): string"));

    let push = with_snapshot(&hier, |s| {
        plan_push_members_down(s, "base.ts", hier["base.ts"].find("id()").unwrap())
    })
    .unwrap();
    let pushed = apply(&hier, &push);
    assert!(pushed["child.ts"].contains("id(): number"));
    assert!(!pushed["base.ts"].contains("id(): number"));

    let arrow = "const add = (a: number, b: number) => {\n  return a + b;\n};\n";
    let conv = plan_quick_refactor(
        arrow,
        "m.ts",
        5,
        5,
        RefactorActionId::ConvertArrowAndFunction,
    )
    .unwrap();
    let conv_res = apply(&map_of(&[("m.ts", arrow)]), &conv);
    assert!(conv_res["m.ts"].contains("function add(a: number, b: number) {"));

    let flip = "if (x < 10) {}\n";
    let fl =
        plan_quick_refactor(flip, "m.js", 5, 5, RefactorActionId::FlipBinaryExpression).unwrap();
    let fl_res = apply(&map_of(&[("m.js", flip)]), &fl);
    assert!(fl_res["m.js"].contains("10 > x"));
}

#[test]
fn textual_rename_leaves_imported_package_members_alone() {
    let files = map_of(&[(
        "client.go",
        "package client\n\nimport \"net/http\"\n\ntype Cache struct{}\n\nfunc (c *Cache) Get(k string) string { return k }\n\nfunc use(c *Cache) {\n\t_ = c.Get(\"a\")\n\t_, _ = http.Get(\"https://x\")\n}\n",
    )]);
    let src = &files["client.go"];
    let off = src.find("Get(k").unwrap();
    let plan = with_snapshot(&files, |s| plan_rename_symbol(s, "client.go", off, "Fetch")).unwrap();
    let out = apply(&files, &plan);
    let text = &out["client.go"];
    assert!(text.contains("func (c *Cache) Fetch(k string)"), "{text}");
    assert!(text.contains("c.Fetch(\"a\")"), "{text}");
    assert!(text.contains("http.Get(\"https://x\")"), "{text}");
    assert!(
        plan.conflicts
            .iter()
            .any(|c| c.message.contains("qualified reference")),
        "qualified renames must be flagged for review"
    );
}

#[test]
fn local_scope_detection_uses_whole_identifiers() {
    // `let MAX_LEN` must not make the module-level constant `MAX` look function-local.
    let files = map_of(&[(
        "lib.rs",
        "const MAX: usize = 3;\n\nfn a() -> usize {\n    let MAX_LEN = 2;\n    MAX + MAX_LEN\n}\n\nfn b() -> usize {\n    MAX\n}\n",
    )]);
    let src = &files["lib.rs"];
    let off = src.find("MAX + MAX_LEN").unwrap();
    let plan = with_snapshot(&files, |s| plan_rename_symbol(s, "lib.rs", off, "LIMIT")).unwrap();
    let out = apply(&files, &plan);
    let text = &out["lib.rs"];
    assert!(text.contains("const LIMIT: usize"), "{text}");
    assert!(text.contains("LIMIT + MAX_LEN"), "{text}");
    assert!(text.contains("fn b() -> usize {\n    LIMIT\n}"), "{text}");
}

#[test]
fn non_ascii_identifiers_are_renamed_whole() {
    let files = map_of(&[("a.py", "def naïve(x):\n    return x\n\nprint(naïve(1))\n")]);
    let src = &files["a.py"];
    let off = src.find("naïve(1)").unwrap() + 1;
    let plan = with_snapshot(&files, |s| plan_rename_symbol(s, "a.py", off, "simple")).unwrap();
    let out = apply(&files, &plan);
    assert_eq!(
        out["a.py"],
        "def simple(x):\n    return x\n\nprint(simple(1))\n"
    );
}

#[test]
fn inline_function_substitutes_simultaneously_and_parenthesizes() {
    let files = map_of(&[(
        "m.go",
        "package m\n\nfunc sub(a int, b int) int {\n\treturn a - b\n}\n\nfunc dbl(a int) int {\n\treturn a * 2\n}\n\nfunc use(a, b, x int) int {\n\treturn sub(b, a) + dbl(x+1)\n}\n",
    )]);
    let src = &files["m.go"];
    let plan = with_snapshot(&files, |s| {
        plan_inline_symbol(s, "m.go", src.find("sub(a int").unwrap())
    })
    .unwrap();
    let out = apply(&files, &plan);
    assert!(
        out["m.go"].contains("return (b - a) + dbl(x+1)"),
        "{}",
        out["m.go"]
    );

    let plan = with_snapshot(&out, |s| {
        plan_inline_symbol(s, "m.go", out["m.go"].find("dbl(a int").unwrap())
    })
    .unwrap();
    let out2 = apply(&out, &plan);
    assert!(
        out2["m.go"].contains("(b - a) + ((x+1) * 2)"),
        "{}",
        out2["m.go"]
    );
}

#[test]
fn inline_keeps_declaration_used_as_a_value() {
    let files = map_of(&[(
        "a.ts",
        "function one() {\n  return 1;\n}\nconst x = one();\nconst f = one;\n",
    )]);
    let src = &files["a.ts"];
    let plan = with_snapshot(&files, |s| {
        plan_inline_symbol(s, "a.ts", src.find("one()").unwrap())
    })
    .unwrap();
    let out = apply(&files, &plan);
    assert!(out["a.ts"].contains("const x = 1;"), "{}", out["a.ts"]);
    assert!(
        out["a.ts"].contains("function one()"),
        "declaration kept: {}",
        out["a.ts"]
    );
    assert!(!plan.conflicts.is_empty());
}

#[test]
fn invert_boolean_acts_on_the_construct_at_the_caret() {
    let src = "if isTrueValue && a == b {\n";
    // Caret on `==`, not on the first operator of the line.
    let plan = plan_invert_boolean(src, "a.go", src.find("==").unwrap() + 1).unwrap();
    let out = {
        let mut t = src.to_string();
        let e = &plan.edits[0];
        t.replace_range(e.start..e.end, &e.new_text);
        t
    };
    assert_eq!(out, "if isTrueValue && a != b {\n");
    // `&&` alone is not an inversion: no action there.
    assert!(plan_invert_boolean(src, "a.go", src.find("&&").unwrap() + 1).is_none());
    // `True` inside an identifier is not a literal: negate the identifier instead.
    let plan = plan_invert_boolean(src, "a.go", src.find("True").unwrap()).unwrap();
    assert_eq!(plan.edits[0].new_text, "!isTrueValue");
}

/// Runs Invert Boolean at the `‸` marker and returns the edited text (`None`: no action).
fn invert_at(rel_path: &str, marked: &str) -> Option<String> {
    let caret = marked.find('‸').expect("caret marker");
    let src = marked.replace('‸', "");
    let plan = plan_invert_boolean(&src, rel_path, caret)?;
    let files = BTreeMap::from([(rel_path.to_string(), src)]);
    Some(apply(&files, &plan).remove(rel_path).unwrap())
}

#[test]
fn invert_boolean_negates_the_whole_operand() {
    let cases = [
        // Issue #19: the selector, not the field name alone.
        ("a.go", "if cfg.en‸abled {", "if !cfg.enabled {"),
        ("a.go", "if c‸fg.enabled {", "if !cfg.enabled {"),
        ("a.go", "if !cfg.en‸abled {", "if cfg.enabled {"),
        (
            "a.go",
            "ok := items[i].Va‸lid() && x",
            "ok := !items[i].Valid() && x",
        ),
        ("a.go", "if load(p).Re‸ady {", "if !load(p).Ready {"),
        ("a.go", "if *opts.ver‸bose {", "if !*opts.verbose {"),
        ("a.go", "if a.\n\t‸b {", "if !a.\n\tb {"),
        // A product is not a dereference.
        ("a.go", "x := n * cfg.Sc‸ale", "x := n * !cfg.Scale"),
        (
            "a.rs",
            "if self.items.is_em‸pty() {",
            "if !self.items.is_empty() {",
        ),
        (
            "a.rs",
            "if !self.items.is_em‸pty() {",
            "if self.items.is_empty() {",
        ),
        ("a.rs", "if *self.fl‸ag {", "if !*self.flag {"),
        (
            "a.rs",
            "let e = it.collect::<Vec<_>>().is_em‸pty();",
            "let e = !it.collect::<Vec<_>>().is_empty();",
        ),
        (
            "a.rs",
            "let e = Vec::<u8>::new().is_em‸pty();",
            "let e = !Vec::<u8>::new().is_empty();",
        ),
        (
            "a.rs",
            "let e = foo\n    .bar()? // why\n    .is_em‸pty();",
            "let e = !foo\n    .bar()? // why\n    .is_empty();",
        ),
        ("a.rs", "if Mode::On‸ {", "if !Mode::On {"),
        ("a.rs", "if \"ab\".is_em‸pty() {", "if !\"ab\".is_empty() {"),
        // A macro's argument list is not a redundant group around a negation.
        ("a.rs", "assert!(cfg.o‸k);", "assert!(!cfg.ok);"),
        ("a.rs", "if matc‸hes!(x, A) {", "if !matches!(x, A) {"),
        (
            "a.ts",
            "if (this.state.load‸ing) {",
            "if (!this.state.loading) {",
        ),
        ("a.ts", "if (a?.b.‸c) {", "if (!a?.b.c) {"),
        ("a.ts", "if (a!.‸b) {", "if (!a!.b) {"),
        ("a.ts", "if (this.#rea‸dy) {", "if (!this.#ready) {"),
        ("a.ts", "if (!(cfg.ena‸bled)) {", "if ((cfg.enabled)) {"),
        (
            "a.ts",
            "if (await api.isRe‸ady()) {",
            "if (!await api.isReady()) {",
        ),
        ("a.js", "if (new Foo().o‸k) {", "if (!new Foo().ok) {"),
        ("a.js", "f(a.‸b, c)", "f(!a.b, c)"),
        ("a.php", "if ($this->ena‸bled) {", "if (!$this->enabled) {"),
        ("a.php", "if (!$this->ena‸bled) {", "if ($this->enabled) {"),
        ("a.php", "if (Config::$de‸bug) {", "if (!Config::$debug) {"),
        ("a.php", "if ($a?->b->‸c) {", "if (!$a?->b->c) {"),
        ("a.py", "if self.ena‸bled:", "if not self.enabled:"),
        ("a.py", "if not self.ena‸bled:", "if self.enabled:"),
        ("a.py", "if not(self.ena‸bled):", "if (self.enabled):"),
        ("a.py", "return a.b‸ and c", "return not a.b and c"),
        ("a.py", "f(x.o‸k, y)", "f(not x.ok, y)"),
        // `not` binds looser than a comparison and cannot be its operand.
        ("a.py", "r = a.b‸ == c", "r = (not a.b) == c"),
        ("a.py", "r = c == a.b‸", "r = c == (not a.b)"),
        ("a.py", "r = x is not a.b‸", "r = x is not (not a.b)"),
        (
            "a.py",
            "if await svc.rea‸dy():",
            "if not await svc.ready():",
        ),
        // PHP `.` concatenates; namespace paths belong to the name.
        (
            "a.php",
            "return $p . $this->en‸abled;",
            "return $p . !$this->enabled;",
        ),
        (
            "a.php",
            "if (App\\Config::$de‸bug) {",
            "if (!App\\Config::$debug) {",
        ),
        (
            "a.php",
            "if (\\in_ar‸ray($x, $a)) {",
            "if (!\\in_array($x, $a)) {",
        ),
        // Comparisons are not generic argument lists, nor a ternary a postfix `?`.
        (
            "a.go",
            "if a<b && c>(cfg).en‸abled {",
            "if a<b && c>!(cfg).enabled {",
        ),
        (
            "a.ts",
            "x = cond?(obj).o‸k:false;",
            "x = cond?!(obj).ok:false;",
        ),
        (
            "a.rs",
            "let e = it.collect::<Vec<(u8, u8)>>().is_em‸pty();",
            "let e = !it.collect::<Vec<(u8, u8)>>().is_empty();",
        ),
        (
            "a.ts",
            "if (get<string | null>().o‸k) {",
            "if (!get<string | null>().ok) {",
        ),
        (
            "a.java",
            "if (new ArrayList<java.lang.String>().isEm‸pty()) {",
            "if (!new ArrayList<java.lang.String>().isEmpty()) {",
        ),
        (
            "a.java",
            "if (outer.new Inner().isVa‸lid()) {",
            "if (!outer.new Inner().isValid()) {",
        ),
        ("a.go", "if <-cfg.do‸ne {", "if !<-cfg.done {"),
        ("a.rs", "if ::my_crate::fl‸ag {", "if !::my_crate::flag {"),
        ("a.rs", "if r#type.en‸abled {", "if !r#type.enabled {"),
        ("a.rs", "if cfg.r#bo‸x {", "if !cfg.r#box {"),
        ("a.ts", "if (!(cfg.en‸abled!)) {", "if ((cfg.enabled!)) {"),
        // `new` is also a property name in JS.
        (
            "a.ts",
            "x = cfg.new\nen‸abled && run()",
            "x = cfg.new\n!enabled && run()",
        ),
        (
            "a.py",
            "if f\"hi {name}\".starts‸with(\"h\"):",
            "if not f\"hi {name}\".startswith(\"h\"):",
        ),
        (
            "a.py",
            "if ‸f\"hi {name}\".startswith(\"h\"):",
            "if not f\"hi {name}\".startswith(\"h\"):",
        ),
        // Inside brackets the comparison continues on the next line; outside it does not.
        (
            "a.py",
            "r = (\n    a.b‸\n    == c\n)",
            "r = (\n    (not a.b)\n    == c\n)",
        ),
        ("a.py", "x = a.b‸\ny = 2", "x = not a.b\ny = 2"),
        // `not` over a comparison is dropped too: that inverts the whole condition.
        ("a.py", "if not a.b‸ in items:", "if a.b in items:"),
        // Private and `$` names, PHP variable variables.
        (
            "a.ts",
            "if (this.#cfg.en‸abled) {",
            "if (!this.#cfg.enabled) {",
        ),
        (
            "a.ts",
            "if (this.$store.en‸abled) {",
            "if (!this.$store.enabled) {",
        ),
        (
            "a.js",
            "if ($('#b').hasCl‸ass('on')) {",
            "if (!$('#b').hasClass('on')) {",
        ),
        ("a.php", "if ($$obj->en‸abled) {", "if (!$$obj->enabled) {"),
        // Members named like keywords are callees; `in` is a name in Go.
        (
            "a.rs",
            "if opt.or(o).is_so‸me() {",
            "if !opt.or(o).is_some() {",
        ),
        (
            "a.ts",
            "if (text.match(re).len‸gth) {",
            "if (!text.match(re).length) {",
        ),
        (
            "a.py",
            "if re.match(p, s).gro‸up(0):",
            "if not re.match(p, s).group(0):",
        ),
        (
            "a.php",
            "if ($q->when($c)->exi‸sts()) {",
            "if (!$q->when($c)->exists()) {",
        ),
        ("a.go", "in <- cfg.do‸ne", "in <- !cfg.done"),
        // A call with a space before its arguments.
        ("a.py", "r = foo‸ (x) == 1", "r = (not foo (x)) == 1"),
        (
            "a.java",
            "if ((boolean) map.ge‸t(k)) {",
            "if (!(boolean) map.get(k)) {",
        ),
        (
            "a.java",
            "if (xs.stream().anyMa‸tch(String::isEmpty)) {",
            "if (!xs.stream().anyMatch(String::isEmpty)) {",
        ),
        (
            "a.ts",
            "if (t(lang)`hi`.starts‸With(\"h\")) {",
            "if (!t(lang)`hi`.startsWith(\"h\")) {",
        ),
        // After a statement header a new expression starts.
        (
            "a.ts",
            "if (ok) (o as Foo).isVa‸lid();",
            "if (ok) !(o as Foo).isValid();",
        ),
        (
            "a.js",
            "if (ok) [a, b].incl‸udes(x);",
            "if (ok) ![a, b].includes(x);",
        ),
        (
            "a.ts",
            "export default (cfg).ena‸bled;",
            "export default !(cfg).enabled;",
        ),
        ("a.py", "if(cfg).ena‸bled:", "if not (cfg).enabled:"),
        // Out of a group that is a receiver or a prefix operand.
        ("a.go", "if (*p‸tr).enabled {", "if !(*ptr).enabled {"),
        (
            "a.ts",
            "if ((await fetchCo‸nfig()).enabled) {",
            "if (!(await fetchConfig()).enabled) {",
        ),
        (
            "a.php",
            "if ((new Vali‸dator())->isValid()) {",
            "if (!(new Validator())->isValid()) {",
        ),
        ("a.ts", "if (!(a.‸b).c) {", "if ((a.b).c) {"),
        ("a.go", "if *(opts.ver‸bose) {", "if !*(opts.verbose) {"),
        // Optional chaining split across lines; a Rust label.
        (
            "a.ts",
            "if (user\n  ?.profile\n  ?.ena‸bled) {",
            "if (!user\n  ?.profile\n  ?.enabled) {",
        ),
        (
            "a.php",
            "if ($u\n    ?->ena‸bled) {",
            "if (!$u\n    ?->enabled) {",
        ),
        ("a.rs", "break 'l *self.fl‸ag;", "break 'l !*self.flag;"),
        // Go, Rust and Python call or index a group after `if`; C-style headers do not.
        (
            "a.rs",
            "if (self.pred‸icate)(x) {",
            "if !(self.predicate)(x) {",
        ),
        (
            "a.go",
            "if (*items)[i].Va‸lid() {",
            "if !(*items)[i].Valid() {",
        ),
        (
            "a.py",
            "if (a or b)[0].en‸abled:",
            "if not (a or b)[0].enabled:",
        ),
        (
            "a.ts",
            "for await (const x of xs) (o as F).isVa‸lid();",
            "for await (const x of xs) !(o as F).isValid();",
        ),
        (
            "a.go",
            "if (v‸.(*Config)).Enabled {",
            "if !(v.(*Config)).Enabled {",
        ),
        ("a.ts", "if ((get‸?.(x)).ok) {", "if (!(get?.(x)).ok) {"),
        (
            "a.java",
            "if ((boolean) (map.ge‸t(k))) {",
            "if (!(boolean) (map.get(k))) {",
        ),
        (
            "a.rs",
            "if (it.ne‸xt()??).is_empty() {",
            "if !(it.next()??).is_empty() {",
        ),
        ("a.rs", "let x = a()? * m.fl‸ag;", "let x = a()? * !m.flag;"),
        ("a.ts", "if (of(cfg).en‸abled) {", "if (!of(cfg).enabled) {"),
        (
            "a.ts",
            "if (new (getCl‸ass())().ok) {",
            "if (!new (getClass())().ok) {",
        ),
        ("a.ts", "if (sql<Row>`S`.o‸k) {", "if (!sql<Row>`S`.ok) {"),
        (
            "a.ts",
            "if (!`hi`.starts‸With(\"h\")) {",
            "if (`hi`.startsWith(\"h\")) {",
        ),
        // The argument of an optional call is no group around the operand.
        (
            "a.ts",
            "if (check?.(fl‸ag).ok) {",
            "if (check?.(!flag).ok) {",
        ),
        (
            "a.java",
            "if (((List<?>) ob‸j).isEmpty()) {",
            "if (!((List<?>) obj).isEmpty()) {",
        ),
        (
            "a.java",
            "if ((boolean) (Boolean) m.ge‸t(k)) {",
            "if (!(boolean) (Boolean) m.get(k)) {",
        ),
        ("a.js", "if (!new.tar‸get) {", "if (new.target) {"),
        // PHP casts and `clone` bind tighter than `!`.
        (
            "a.php",
            "if ((bool) (new Vali‸dator())->isValid()) {",
            "if (!(bool) (new Validator())->isValid()) {",
        ),
        (
            "a.php",
            "if (((object) $a‸rr)->on) {",
            "if (!((object) $arr)->on) {",
        ),
        (
            "a.php",
            "if ((clone $o‸bj)->isValid()) {",
            "if (!(clone $obj)->isValid()) {",
        ),
        (
            "a.ts",
            "if (u\n  ?.h()\n  ?.(a)\n  .o‸k) {",
            "if (!u\n  ?.h()\n  ?.(a)\n  .ok) {",
        ),
        ("a.rs", "Mode::On => ::k::fl‸ag,", "Mode::On => !::k::flag,"),
        (
            "a.rs",
            "if <T as V>::is_va‸lid(&x) {",
            "if !<T as V>::is_valid(&x) {",
        ),
        (
            "a.php",
            "if (getType(STRING)[0]->isVa‸lid()) {",
            "if (!getType(STRING)[0]->isValid()) {",
        ),
        ("a.php", "if (!@unli‸nk($p)) {", "if (@unlink($p)) {"),
        ("a.java", "if ((cfg.fl‸ags)[i]) {", "if (!(cfg.flags)[i]) {"),
        // A group after a block that ends on an earlier line, or inside an interpolation.
        (
            "a.rs",
            "if d {\n    log();\n}\n(*ptr).en‸abled",
            "if d {\n    log();\n}\n!(*ptr).enabled",
        ),
        (
            "a.ts",
            "const s = `${(c as C).en‸abled}`;",
            "const s = `${!(c as C).enabled}`;",
        ),
        // PHP keywords are case-insensitive.
        (
            "a.php",
            "if ($a OR (new V())->isVa‸lid()) {",
            "if ($a OR !(new V())->isValid()) {",
        ),
    ];
    for (path, marked, expected) in cases {
        assert_eq!(
            invert_at(path, marked).as_deref(),
            Some(expected),
            "{path}: {marked:?}"
        );
    }
}

#[test]
fn invert_boolean_round_trips_and_titles_the_operand() {
    let src = "if cfg.enabled {";
    let plan = plan_invert_boolean(src, "a.go", src.find("enabled").unwrap()).unwrap();
    assert_eq!(plan.title, "Invert Boolean 'cfg.enabled'");
    let once = invert_at("a.go", "if cfg.en‸abled {").unwrap();
    let back = plan_invert_boolean(&once, "a.go", once.find("enabled").unwrap()).unwrap();
    assert_eq!(back.title, "Invert Boolean '!cfg.enabled'");
    let files = BTreeMap::from([("a.go".to_string(), once)]);
    assert_eq!(apply(&files, &back)["a.go"], src);
}

#[test]
fn invert_boolean_offers_nothing_when_the_receiver_is_not_delimited() {
    // A composite literal receiver: no action rather than `Config{}.!enabled`.
    assert_eq!(
        invert_at("a.go", "if (Config{}).enabled‸ {"),
        Some("if !(Config{}).enabled {".into())
    );
    assert_eq!(invert_at("a.go", "if Config{}.enabled‸ {"), None);
    assert_eq!(invert_at("a.py", "if {\"a\": c}[\"a\"].en‸abled:"), None);
    assert_eq!(invert_at("a.ts", "if ({ a: c }[\"a\"].en‸abled) {"), None);
    // A private name alone is no operand.
    assert_eq!(invert_at("a.ts", "if (#rea‸dy in this) {"), None);
    // A comment glued to a string literal receiver.
    assert_eq!(invert_at("a.rs", "if /*c*/\"ab\".is_em‸pty() {"), None);
    // An argument list after a callee that is not understood.
    assert_eq!(
        invert_at("a.ts", "if (parse<{ ok: boolean }>(fl‸ag).ok) {"),
        None
    );
    // A regex literal is not delimited.
    assert_eq!(invert_at("a.ts", "if (/a|b/i.te‸st(s)) {"), None);
    // A Java method reference is no boolean.
    assert_eq!(invert_at("a.java", "xs.filter(String::isEm‸pty)"), None);
    // One part of an implicitly concatenated Python string is not the receiver.
    assert_eq!(
        invert_at("a.py", "if (\"a \"\n    \"b\".starts‸with(\"a\")):"),
        None
    );
}
