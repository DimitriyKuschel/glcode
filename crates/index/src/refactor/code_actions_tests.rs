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
