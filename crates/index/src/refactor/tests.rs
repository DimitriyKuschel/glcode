use std::collections::BTreeMap;

use super::*;
use crate::metadata::GoModuleInfo;

/// Plans `moves` over an in-memory project and returns the post-edit content of every file
/// (keyed by post-move path) plus the plan.
fn run(
    files: &[(&str, &str)],
    moves: &[PathMove],
    go: &[GoModuleInfo],
) -> (BTreeMap<String, String>, MovePlan) {
    let map: BTreeMap<String, String> = files
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
    let list: Vec<String> = map.keys().cloned().collect();
    let read = |p: &str| map.get(p).cloned();
    let snapshot = ProjectSnapshot {
        files: &list,
        read: &read,
        go_modules: go,
    };
    let plan = plan_reference_updates(&snapshot, moves);
    let mapper = Mapper { moves };
    let mut result: BTreeMap<String, String> = map
        .iter()
        .map(|(p, c)| (mapper.map(p), c.clone()))
        .collect();
    let mut by_file: BTreeMap<String, Vec<&ReferenceEdit>> = BTreeMap::new();
    for e in &plan.edits {
        by_file.entry(e.rel_path.clone()).or_default().push(e);
    }
    for (path, mut edits) in by_file {
        let text = result
            .get_mut(&path)
            .expect("edited file exists after move");
        edits.sort_by_key(|e| std::cmp::Reverse(e.start));
        for e in edits {
            assert_eq!(&text[e.start..e.end], e.old_text);
            text.replace_range(e.start..e.end, &e.new_text);
        }
    }
    (result, plan)
}

fn mv(old: &str, new: &str) -> PathMove {
    PathMove {
        old: old.into(),
        new: new.into(),
        is_dir: false,
    }
}

fn mv_dir(old: &str, new: &str) -> PathMove {
    PathMove {
        old: old.into(),
        new: new.into(),
        is_dir: true,
    }
}

#[test]
fn path_helpers() {
    assert_eq!(relative_spec("src", "src/utils/a"), "./utils/a");
    assert_eq!(relative_spec("src/lib/deep", "src/a"), "../../a");
    assert_eq!(relative_spec("", "a"), "./a");
    assert_eq!(normalize("src/./a/../b"), Some("src/b".into()));
    assert_eq!(normalize("../x"), None);
    assert_eq!(
        js::strip_jsonc("{\"a\": 1, // c\n \"b\": [2,], /* x */}"),
        "{\"a\": 1, \n \"b\": [2] }"
    );
}

#[test]
fn typescript_rename_updates_relative_alias_and_esm_imports() {
    let files = [
        (
            "tsconfig.json",
            "{ \"compilerOptions\": { \"baseUrl\": \".\", \"paths\": { \"@/*\": [\"src/*\"] } } }",
        ),
        (
            "src/a.ts",
            "import { x } from './utils/helper';\nconst y = require(\"./utils/helper\");\n",
        ),
        (
            "src/b.ts",
            "import { x } from '@/utils/helper';\nimport type { T } from './types';\n",
        ),
        ("src/esm.ts", "export * from './utils/helper.js';\n"),
        ("src/types.ts", "export type T = 1;\n"),
        (
            "src/utils/helper.ts",
            "import a from '../a';\nexport const x = 1;\n",
        ),
    ];
    let (out, plan) = run(
        &files,
        &[mv("src/utils/helper.ts", "src/utils/strings.ts")],
        &[],
    );
    assert_eq!(
        out["src/a.ts"],
        "import { x } from './utils/strings';\nconst y = require(\"./utils/strings\");\n"
    );
    assert_eq!(
        out["src/b.ts"],
        "import { x } from '@/utils/strings';\nimport type { T } from './types';\n"
    );
    assert_eq!(out["src/esm.ts"], "export * from './utils/strings.js';\n");
    assert_eq!(
        out["src/utils/strings.ts"],
        "import a from '../a';\nexport const x = 1;\n"
    );
    assert_eq!(plan.files_affected(), 3);
}

#[test]
fn typescript_move_rebases_own_imports_and_directory_index() {
    let files = [
        (
            "src/a.ts",
            "import { x } from './utils/helper';\nimport * as u from './utils';\n",
        ),
        ("src/utils/index.ts", "export * from './helper';\n"),
        ("src/utils/helper.ts", "import a from '../a';\n"),
    ];
    let (out, _) = run(
        &files,
        &[mv("src/utils/helper.ts", "src/lib/deep/helper.ts")],
        &[],
    );
    assert_eq!(out["src/lib/deep/helper.ts"], "import a from '../../a';\n");
    assert_eq!(
        out["src/a.ts"],
        "import { x } from './lib/deep/helper';\nimport * as u from './utils';\n"
    );
    assert_eq!(
        out["src/utils/index.ts"],
        "export * from '../lib/deep/helper';\n"
    );

    let (out, _) = run(&files, &[mv_dir("src/utils", "src/shared")], &[]);
    assert_eq!(
        out["src/a.ts"],
        "import { x } from './shared/helper';\nimport * as u from './shared';\n"
    );
    assert_eq!(out["src/shared/helper.ts"], "import a from '../a';\n");
}

#[test]
fn web_references_follow_renamed_files() {
    let files = [
        (
            "docs/index.md",
            "See [guide](./guide.md) and ![img](img/logo.png).\n",
        ),
        ("docs/guide.md", "# Guide\n"),
        ("docs/img/logo.png", ""),
        (
            "web/app.css",
            "@import './base.css';\nbody { background: url(../docs/img/logo.png); }\n",
        ),
        ("web/base.css", ""),
    ];
    let (out, _) = run(
        &files,
        &[
            mv("docs/guide.md", "docs/handbook.md"),
            mv_dir("docs/img", "docs/images"),
        ],
        &[],
    );
    assert_eq!(
        out["docs/index.md"],
        "See [guide](./handbook.md) and ![img](images/logo.png).\n"
    );
    assert_eq!(
        out["web/app.css"],
        "@import './base.css';\nbody { background: url(../docs/images/logo.png); }\n"
    );
}

#[test]
fn go_package_directory_rename_updates_import_paths() {
    let go = [GoModuleInfo {
        rel_dir: String::new(),
        module_path: "example.com/app".into(),
        go_version: None,
    }];
    let files = [
        ("main.go", "package main\n\nimport (\n\t\"fmt\"\n\tauth \"example.com/app/internal/auth\"\n\t\"example.com/app/internal/auth/token\"\n\t\"example.com/app/internal/authz\"\n)\n"),
        ("cmd/tool.go", "package main\n\nimport \"example.com/app/internal/auth\"\n"),
        ("internal/auth/service.go", "package auth\n"),
        ("internal/auth/token/token.go", "package token\n"),
        ("internal/authz/z.go", "package authz\n"),
    ];
    let (out, plan) = run(&files, &[mv_dir("internal/auth", "internal/identity")], &go);
    assert_eq!(
        out["main.go"],
        "package main\n\nimport (\n\t\"fmt\"\n\tauth \"example.com/app/internal/identity\"\n\t\"example.com/app/internal/identity/token\"\n\t\"example.com/app/internal/authz\"\n)\n"
    );
    assert_eq!(
        out["cmd/tool.go"],
        "package main\n\nimport \"example.com/app/internal/identity\"\n"
    );
    assert_eq!(plan.edits.len(), 3);

    // Renaming a single file needs no import changes in Go.
    let (_, plan) = run(
        &files,
        &[mv("internal/auth/service.go", "internal/auth/svc.go")],
        &go,
    );
    assert!(plan.edits.is_empty());
}

#[test]
fn python_module_rename_updates_imports_and_usages() {
    let files = [
        ("app/__init__.py", ""),
        ("app/services/__init__.py", "from .users import get_user\n"),
        ("app/services/users.py", "def get_user(): ...\n"),
        (
            "app/main.py",
            "import app.services.users\nfrom app.services.users import get_user\nfrom app.services import users\n\napp.services.users.get_user()\nusers.get_user()\n",
        ),
        ("app/api/routes.py", "from ..services.users import get_user as g\n"),
    ];
    let (out, _) = run(
        &files,
        &[mv("app/services/users.py", "app/services/accounts.py")],
        &[],
    );
    assert_eq!(
        out["app/services/__init__.py"],
        "from .accounts import get_user\n"
    );
    assert_eq!(
        out["app/main.py"],
        "import app.services.accounts\nfrom app.services.accounts import get_user\nfrom app.services import accounts\n\napp.services.accounts.get_user()\naccounts.get_user()\n"
    );
    assert_eq!(
        out["app/api/routes.py"],
        "from ..services.accounts import get_user as g\n"
    );
}

#[test]
fn python_move_rebases_relative_imports_of_the_moved_module() {
    let files = [
        ("pkg/__init__.py", ""),
        ("pkg/a.py", "from .b import f\n"),
        ("pkg/b.py", "def f(): ...\n"),
        ("pkg/sub/__init__.py", ""),
    ];
    let (out, _) = run(&files, &[mv("pkg/a.py", "pkg/sub/a.py")], &[]);
    assert_eq!(out["pkg/sub/a.py"], "from ..b import f\n");
}

#[test]
fn rust_module_rename_updates_mod_and_paths() {
    let files = [
        ("Cargo.toml", "[package]\nname = \"my-lib\"\n"),
        (
            "src/lib.rs",
            "pub mod utils;\nmod other;\npub use utils::helper;\nuse self::utils::x;\n",
        ),
        ("src/utils.rs", "pub fn helper() {}\n"),
        (
            "src/other.rs",
            "use super::utils::helper;\nuse crate::utils::x;\nuse crate::utils_ext::y;\n",
        ),
        ("tests/it.rs", "use my_lib::utils::helper;\n"),
    ];
    let (out, plan) = run(&files, &[mv("src/utils.rs", "src/helpers.rs")], &[]);
    assert_eq!(
        out["src/lib.rs"],
        "pub mod helpers;\nmod other;\npub use helpers::helper;\nuse self::helpers::x;\n"
    );
    assert_eq!(
        out["src/other.rs"],
        "use super::helpers::helper;\nuse crate::helpers::x;\nuse crate::utils_ext::y;\n"
    );
    assert_eq!(out["tests/it.rs"], "use my_lib::helpers::helper;\n");
    assert!(plan.notes.is_empty());

    let (_, plan) = run(&files, &[mv("src/utils.rs", "src/core/utils.rs")], &[]);
    assert!(plan.edits.is_empty());
    assert_eq!(
        plan.notes,
        vec![PlanNote::RustModuleMoved("src/core/utils.rs".into())]
    );
}

#[test]
fn php_psr4_class_rename_and_move() {
    let files = [
        ("composer.json", r#"{"autoload": {"psr-4": {"App\\": "src/"}}}"#),
        ("src/Models/User.php", "<?php\nnamespace App\\Models;\n\nclass User\n{\n    public static function make(): User { return new User(); }\n}\n"),
        ("src/Models/Post.php", "<?php\nnamespace App\\Models;\n\nclass Post\n{\n    public function author(): User {}\n}\n"),
        (
            "src/Http/UserController.php",
            "<?php\nnamespace App\\Http;\n\nuse App\\Models\\User;\n\nclass UserController\n{\n    public function show() { $user = User::find(1); return \\App\\Models\\User::class; }\n}\n",
        ),
        ("bootstrap.php", "<?php\nrequire __DIR__ . '/src/Models/User.php';\n"),
    ];
    let (out, _) = run(
        &files,
        &[mv("src/Models/User.php", "src/Models/Account.php")],
        &[],
    );
    assert_eq!(
        out["src/Models/Account.php"],
        "<?php\nnamespace App\\Models;\n\nclass Account\n{\n    public static function make(): Account { return new Account(); }\n}\n"
    );
    assert_eq!(out["src/Models/Post.php"], "<?php\nnamespace App\\Models;\n\nclass Post\n{\n    public function author(): Account {}\n}\n");
    assert_eq!(
        out["src/Http/UserController.php"],
        "<?php\nnamespace App\\Http;\n\nuse App\\Models\\Account;\n\nclass UserController\n{\n    public function show() { $user = Account::find(1); return \\App\\Models\\Account::class; }\n}\n"
    );
    assert_eq!(
        out["bootstrap.php"],
        "<?php\nrequire __DIR__ . '/src/Models/Account.php';\n"
    );

    let (out, plan) = run(
        &files,
        &[mv("src/Models/User.php", "src/Domain/User.php")],
        &[],
    );
    assert!(out["src/Domain/User.php"].contains("namespace App\\Domain;"));
    assert_eq!(out["src/Models/Post.php"], "<?php\nnamespace App\\Models;\nuse App\\Domain\\User;\n\nclass Post\n{\n    public function author(): User {}\n}\n");
    assert!(out["src/Http/UserController.php"].contains("use App\\Domain\\User;"));
    assert!(out["src/Http/UserController.php"].contains("\\App\\Domain\\User::class"));
    assert_eq!(
        out["bootstrap.php"],
        "<?php\nrequire __DIR__ . '/src/Domain/User.php';\n"
    );
    assert_eq!(
        plan.notes,
        vec![PlanNote::PhpNamespaceChanged("App\\Domain\\User".into())]
    );
}
