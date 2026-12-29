//! `glcode-ui`: clean-room JetBrains-style workbench model, 3-edge docking layout,
//! geometric SVG icon registry, deterministic headless snapshot test engine,
//! and native desktop GUI (`gui` feature: GTK3 + Cairo + Pango; GPUI seam in ADR-0001).

pub mod code_sense;
pub mod er_layout;
pub mod fileops;
pub mod headless;
pub mod icons;
pub mod layout;
pub mod tabs;
pub mod workbench;

#[cfg(feature = "gui")]
pub mod gui;

pub use headless::{render_headless_frame, render_scene_ascii, render_scene_svg, SceneFrame};
pub use icons::IconId;
pub use layout::{
    ComputedWorkbenchGeometry, DetachedWindowSpec, DockEdge, DockLayout, LayoutRect,
    SplitOrientation, ToolWindowId,
};
pub use tabs::{TabGroup, TAB_GROUP_COLORS};
pub use workbench::{
    DiskSyncReport, OpenTab, ProjectTreeMode, SaveAllReport, WorkbenchState, WorkspaceLoadProgress,
};

#[cfg(feature = "gui")]
pub use gui::{launch_desktop_ide, launch_welcome_or_ide, svg_icons_supported};

/// Version and Git commit of this build, for example `0.1.1 (81e616a)` (see `build.rs`).
pub const VERSION: &str = env!("GLCODE_VERSION");

#[cfg(test)]
mod tests {
    use super::*;
    use glcode_index::search::SearchScope;
    use std::path::Path;

    fn sample_go_fixture() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/sample-go-app")
            .canonicalize()
            .expect("sample-go-app fixture must exist")
    }

    #[test]
    fn headless_workbench_keyboard_navigation_and_snapshot_render() {
        let mut wb = WorkbenchState::open_workspace(&sample_go_fixture()).unwrap();
        assert!(!wb.open_tabs.is_empty());
        assert_eq!(wb.plugin_host.list_plugins().len(), 9);

        // Keyboard shortcut Double Shift -> Search Everywhere -> jump to TokenService
        assert!(wb.handle_shortcut("Double Shift").is_some());
        assert!(wb.search_modal.open);
        wb.query_search_everywhere("NTS", SearchScope::Symbols);
        let nav = wb.accept_search_hit().unwrap().unwrap();
        assert!(nav.contains("service.go"));
        assert!(!wb.search_modal.open);

        // Render deterministic headless scene + SVG + ASCII snapshots
        let frame = render_headless_frame(&wb, 1440, 900);
        assert_eq!(frame.geometry.topbar.height, 40);
        assert!(frame.geometry.left_dock.is_some());
        assert!(frame.geometry.bottom_dock.is_some());
        assert!(!frame.visible_lines.is_empty());

        let svg = render_scene_svg(&frame);
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("</svg>"));

        let ascii = render_scene_ascii(&frame);
        assert!(ascii.contains("GLCode — sample-go-app"));

        // Live SQLite scratch console inside Workbench
        let res = wb.execute_sql_scratch("SELECT 2 + 2 AS answer").unwrap();
        assert_eq!(res.rows.len(), 1);

        // Toggle theme & locale + split editor + detach window
        wb.cycle_theme();
        wb.toggle_locale();
        wb.dispatch_action("glcode.splitVertical");
        wb.layout.detach_file_window("internal/auth/service.go");
        let split_frame = render_headless_frame(&wb, 1440, 900);
        assert!(split_frame.geometry.editor_secondary.is_some());
        assert_eq!(wb.layout.detached_windows.len(), 1);
    }

    #[test]
    fn clean_room_svg_icons_are_valid() {
        for icon in [
            IconId::Folder,
            IconId::FileCode,
            IconId::Search,
            IconId::Play,
            IconId::Bug,
            IconId::GitBranch,
            IconId::Terminal,
            IconId::Database,
            IconId::Sparkles,
            IconId::Bookmark,
            IconId::Lightbulb,
            IconId::Wrench,
            IconId::SplitVertical,
            IconId::SplitHorizontal,
            IconId::ArrowLeft,
            IconId::ArrowRight,
            IconId::ListTree,
            IconId::GitCommit,
            IconId::GitMerge,
            IconId::GitPush,
            IconId::GitPull,
            IconId::GitFetch,
            IconId::GitTag,
            IconId::GitStash,
            IconId::GitDiff,
            IconId::Star,
            IconId::Cloud,
            IconId::Undo,
            IconId::Filter,
        ] {
            let svg = icon.svg("#4E9AF1");
            assert!(svg.starts_with("<svg"));
            assert!(svg.contains("#4E9AF1"));
        }
    }

    #[test]
    fn code_sense_bookmarks_navigation_and_refactor_apply() {
        let mut wb = WorkbenchState::open_workspace(&sample_go_fixture()).unwrap();
        wb.open_file("internal/auth/service.go", Some(1)).unwrap();

        // Bookmarks: anonymous + mnemonic + jump + label + remove
        wb.jump_active_to_line_col(5, 1);
        assert!(wb.toggle_bookmark_at_caret().unwrap());
        assert!(wb.bookmark_at("internal/auth/service.go", 5).is_some());
        assert!(!wb.toggle_bookmark_at_caret().unwrap());
        assert!(wb.bookmark_at("internal/auth/service.go", 5).is_none());

        assert!(wb
            .toggle_mnemonic_bookmark_at_caret('3', Some("Auth core"))
            .unwrap());
        wb.open_file("cmd/server/main.go", Some(1)).unwrap();
        assert_eq!(wb.active_tab().unwrap().rel_path, "cmd/server/main.go");
        assert!(wb.jump_to_mnemonic_bookmark('3'));
        assert_eq!(
            wb.active_tab().unwrap().rel_path,
            "internal/auth/service.go"
        );

        // Navigation Back / Forward
        assert!(wb.navigate_back());
        assert_eq!(wb.active_tab().unwrap().rel_path, "cmd/server/main.go");
        assert!(wb.navigate_forward());
        assert_eq!(
            wb.active_tab().unwrap().rel_path,
            "internal/auth/service.go"
        );

        // Clean up bookmark from shared workspace state db
        wb.remove_bookmark("internal/auth/service.go", 5);

        // Code Sense completion, hover, usages & occurrences
        let content = wb.active_tab().unwrap().doc.buffer.to_string();
        if let Some(pos) = content.find("NewTokenService") {
            let (l0, c0) = wb.active_tab().unwrap().doc.buffer.byte_to_line_col(pos);
            wb.jump_active_to_line_col(l0 as u32 + 1, c0 as u32 + 1);
            let hover = code_sense::hover_at(&wb, l0, c0);
            assert_eq!(hover.title, "NewTokenService");
            assert!(hover.signature.is_some());
            let usages = code_sense::find_usages(&wb, pos);
            assert!(!usages.is_empty());
            let cands = wb.complete_at_caret(0);
            assert!(!cands.is_empty());
        }

        // In-File Find & Smart Editing (in-memory without saving over fixture)
        wb.update_in_file_find("func", glcode_editor::DocumentFindOptions::default());
        assert!(!wb.in_file_matches.is_empty());
        assert!(wb.jump_in_file_match(true).is_some());

        wb.extend_selection();
        assert!(!wb.active_tab().unwrap().doc.cursors.primary().is_empty());
        wb.shrink_selection();

        // Folding
        wb.fold_all();
        wb.unfold_all();
    }

    /// A file the external formatter rejects stays as it is (#49), and `rustfmt` formats with
    /// the crate's edition (#50): a let chain needs 2024, where 2021 rejects it.
    #[test]
    fn reformat_leaves_rejected_files_alone_and_uses_the_crate_edition() {
        use glcode_editor::EditorLanguage;

        let dir =
            std::env::temp_dir().join(format!("glcode-reformat-reject-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let broken = "package main\n\nfunc f() {\n\tif true {\n\treturn\n}\n";
        let chain = "fn f(a: Option<i32>) {\n    if let Some(x) = a\n        && x > 0\n    {}\n}\n";
        std::fs::write(dir.join("main.go"), broken).unwrap();
        std::fs::write(dir.join("src/lib.rs"), chain).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        let installed = |file: &str, lang: EditorLanguage, sample: &str| {
            let res = code_sense::try_external_formatter(&dir.join(file), lang, sample);
            matches!(res, Some(Ok(_)))
        };
        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        if installed("main.go", EditorLanguage::Go, "package main\n") {
            wb.open_file("main.go", Some(1)).unwrap();
            assert!(!wb.format_active_file().unwrap());
            assert_eq!(wb.active_tab().unwrap().doc.buffer.to_string(), broken);
            assert!(
                wb.status_message.starts_with("Not reformatted"),
                "{}",
                wb.status_message
            );
        }
        // Asked of rustfmt itself, so a regression in the edition GLCode passes cannot
        // skip the check.
        let rustfmt_2024 = glcode_lsp::resolve_server_binary("rustfmt").is_some_and(|exe| {
            use std::io::Write;
            use std::process::{Command, Stdio};
            let Ok(mut child) = Command::new(exe)
                .args(["--edition", "2024"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                return false;
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(chain.as_bytes());
            }
            child.wait().is_ok_and(|status| status.success())
        });
        if rustfmt_2024 {
            wb.open_file("src/lib.rs", Some(1)).unwrap();
            assert!(!wb.format_active_file().unwrap());
            // Formatted as it is, not rejected (both leave the file unchanged).
            assert_eq!(wb.status_message, "File is already formatted");
            assert_eq!(wb.active_tab().unwrap().doc.buffer.to_string(), chain);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reformat on Save (`editor.reformat_on_save`): off by default; Save and Save All
    /// reformat, auto-save does not, and the caret stays on its line.
    #[test]
    fn reformat_on_save_runs_on_save_and_save_all_only() {
        use glcode_editor::EditorLanguage;

        let dir = std::env::temp_dir().join(format!("glcode-format-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let messy = "fn  a() {}\nfn b() {\n    let y = 2;\n}\n";
        let clean = "fn a() {}\nfn b() {\n    let y = 2;\n}\n";
        if !matches!(
            code_sense::try_external_formatter(&dir.join("lib.rs"), EditorLanguage::Rust, messy),
            Some(Ok(_))
        ) {
            return; // rustfmt is not installed
        }
        assert!(
            !glcode_core::settings::Settings::default()
                .editor
                .reformat_on_save
        );
        let disk = || std::fs::read_to_string(dir.join("lib.rs")).unwrap();
        let reset = |wb: &mut WorkbenchState| {
            std::fs::write(dir.join("lib.rs"), messy).unwrap();
            while !wb.open_tabs.is_empty() {
                wb.close_tab(0);
            }
            wb.open_file("lib.rs", Some(3)).unwrap();
        };

        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        reset(&mut wb);
        wb.save_active_file().unwrap();
        assert_eq!(disk(), messy, "off by default");

        wb.settings.editor.reformat_on_save = true;
        reset(&mut wb);
        let line_col = |wb: &WorkbenchState| {
            let doc = &wb.active_tab().unwrap().doc;
            let caret = doc.cursors.primary().head;
            let line = doc.buffer.byte_to_line(caret);
            (line, caret - doc.buffer.line_to_byte(line))
        };
        let before = line_col(&wb);
        wb.save_active_file().unwrap();
        assert_eq!(disk(), clean);
        // Line 1 lost a space: the caret on line 3 keeps its line and column.
        assert_eq!(line_col(&wb), before);
        assert!(!wb.active_tab().unwrap().doc.dirty);

        // A caret on the reformatted line stays on it.
        reset(&mut wb);
        wb.active_tab_mut().unwrap().doc.cursors = glcode_editor::CursorSet::new(6);
        wb.save_active_file().unwrap();
        assert_eq!(disk(), clean);
        assert_eq!(line_col(&wb).0, 0);

        // Auto-save saves as it is; Save All reformats.
        reset(&mut wb);
        wb.type_text(" ").unwrap();
        assert!(wb.save_all_dirty_files().failed.is_empty());
        assert!(disk().starts_with("fn  a"), "{}", disk());
        wb.type_text(" ").unwrap();
        assert!(wb.save_all_files().failed.is_empty());
        assert!(disk().starts_with("fn a() {}\n"), "{}", disk());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `editor.languages`: a language's own indentation applies to its files, others keep the
    /// editor's.
    #[test]
    fn indentation_follows_the_language_of_the_file() {
        use glcode_core::settings::IndentSettings;
        let dir = std::env::temp_dir().join(format!("glcode-lang-indent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.py"), "x\n").unwrap();
        std::fs::write(dir.join("lib.rs"), "x\n").unwrap();
        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        // Go indents with tabs, as gofmt does, unless the settings say otherwise.
        assert_eq!(wb.settings.editor.indent_for("go"), (4, false));
        wb.settings.editor.languages.insert(
            "python".into(),
            IndentSettings {
                tab_size: Some(2),
                insert_spaces: None,
            },
        );
        for (file, indented) in [("app.py", "  x\n"), ("lib.rs", "    x\n")] {
            wb.open_file(file, Some(1)).unwrap();
            wb.indent_lines(false).unwrap();
            assert_eq!(
                wb.active_tab().unwrap().doc.buffer.to_string(),
                indented,
                "{file}"
            );
        }
        assert_eq!(wb.indent_of(wb.active_tab), (4, true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `editor.trim_trailing_whitespace` and `editor.insert_final_newline`: off by default;
    /// Save and Save All apply them, auto-save does not.
    #[test]
    fn whitespace_cleanup_runs_on_save_and_save_all_only() {
        let dir = std::env::temp_dir().join(format!("glcode-trim-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let disk = || std::fs::read_to_string(dir.join("notes.txt")).unwrap();
        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        let reset = |wb: &mut WorkbenchState| {
            std::fs::write(dir.join("notes.txt"), "a  \nb\t").unwrap();
            while !wb.open_tabs.is_empty() {
                wb.close_tab(0);
            }
            wb.open_file("notes.txt", Some(1)).unwrap();
            // Edit line 2 and leave the caret there: line 1 is not the caret line.
            let doc = &mut wb.active_tab_mut().unwrap().doc;
            doc.cursors = glcode_editor::CursorSet::new(doc.buffer.len_bytes());
            wb.type_text("c").unwrap();
        };

        let editor = &glcode_core::settings::Settings::default().editor;
        assert!(!editor.trim_trailing_whitespace && !editor.insert_final_newline);
        reset(&mut wb);
        wb.save_active_file().unwrap();
        assert_eq!(disk(), "a  \nb\tc", "off by default");

        wb.settings.editor.trim_trailing_whitespace = true;
        wb.settings.editor.insert_final_newline = true;
        reset(&mut wb);
        wb.save_active_file().unwrap();
        assert_eq!(disk(), "a\nb\tc\n");
        assert!(!wb.active_tab().unwrap().doc.dirty);

        reset(&mut wb);
        assert!(wb.save_all_dirty_files().failed.is_empty());
        assert_eq!(disk(), "a  \nb\tc", "auto-save changes nothing");
        wb.type_text("d").unwrap();
        assert!(wb.save_all_files().failed.is_empty());
        assert_eq!(disk(), "a\nb\tcd\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reformat_keeps_files_the_external_formatter_accepts() {
        use glcode_editor::EditorLanguage;

        let dir = std::env::temp_dir().join(format!("glcode-reformat-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // The built-in formatter would change all of these: the label, the continuation line,
        // the bound and the two blank lines.
        let go = "package main\n\nfunc f(a, b bool) {\nouter:\n\tfor {\n\t\tif a &&\n\t\t\tb {\n\t\t\tbreak outer\n\t\t}\n\t}\n}\n";
        let rust = "fn f<T>(t: T) -> T\nwhere\n    T: Copy,\n{\n    t\n}\n";
        let python = "def f():\n    pass\n\n\ndef g():\n    pass\n";
        for (name, lang, clean, messy) in [
            ("main.go", EditorLanguage::Go, go, "package  main\n"),
            ("lib.rs", EditorLanguage::Rust, rust, "fn  f() {}\n"),
            ("a.py", EditorLanguage::Python, python, "x=1\n"),
        ] {
            // Skip languages whose formatter is not installed.
            if !matches!(
                code_sense::try_external_formatter(&dir.join(name), lang, messy),
                Some(Ok(_))
            ) {
                continue;
            }
            std::fs::write(dir.join(name), clean).unwrap();
            let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
            wb.open_file(name, Some(1)).unwrap();
            assert!(!wb.format_active_file().unwrap(), "{name}");
            assert_eq!(wb.active_tab().unwrap().doc.buffer.to_string(), clean);
            assert!(!wb.active_tab().unwrap().doc.dirty);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn php_format_preserves_highlighting_and_git_stash_reloads_open_tab() {
        use std::process::Command;

        let dir =
            std::env::temp_dir().join(format!("glcode-stash-sync-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let original = "<?php\nclass Order {\npublic function total(int $qty): int {\n$price = 10;\nreturn $qty * $price;\n}\n}\n";
        let php_file = dir.join("order.php");
        std::fs::write(&php_file, original).unwrap();

        // Initialize a real git repo and commit the initial PHP file.
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@glcode.local"],
            vec!["config", "user.name", "GLCode Test"],
            vec!["add", "order.php"],
            vec!["commit", "-q", "-m", "initial"],
        ] {
            let st = Command::new("git")
                .args(&args)
                .current_dir(&dir)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        }

        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        wb.open_file("order.php", Some(1)).unwrap();

        // 1. Format PHP file and assert every line's highlight matches a fresh document.
        assert!(wb.format_active_file().unwrap());
        let formatted_text = wb.active_tab().unwrap().doc.buffer.to_string();
        assert_ne!(formatted_text, original);
        let fresh = glcode_editor::EditorDocument::from_text(
            &formatted_text,
            glcode_editor::EditorLanguage::Php,
        );
        for ln in 0..fresh.buffer.line_count() {
            assert_eq!(
                wb.active_tab().unwrap().doc.highlight_line(ln),
                fresh.highlight_line(ln),
                "stale highlighting after PHP format on line {ln}"
            );
        }

        // Save formatted changes so working tree has tracked modifications, then stash externally.
        wb.save_active_file().unwrap();
        wb.refresh_git();
        assert!(!wb.active_tab().unwrap().gutter_diff.is_empty());

        let stash_st = Command::new("git")
            .args(["stash", "push", "-q", "-m", "test-stash"])
            .current_dir(&dir)
            .status()
            .unwrap();
        assert!(stash_st.success(), "git stash failed");

        // 2. sync_external_changes must reload the open clean tab and refresh Git state immediately.
        let report = wb.sync_external_changes();
        assert_eq!(report.reloaded_tabs, vec!["order.php".to_string()]);
        assert!(report.git_changed);
        assert_eq!(wb.active_tab().unwrap().doc.buffer.to_string(), original);
        assert!(!wb.active_tab().unwrap().doc.dirty);
        assert!(wb.active_tab().unwrap().gutter_diff.is_empty());
        assert!(wb.git_status.is_empty());

        // Highlighting after external reload must also be exact.
        let fresh_orig =
            glcode_editor::EditorDocument::from_text(original, glcode_editor::EditorLanguage::Php);
        for ln in 0..fresh_orig.buffer.line_count() {
            assert_eq!(
                wb.active_tab().unwrap().doc.highlight_line(ln),
                fresh_orig.highlight_line(ln),
                "stale highlighting after stash reload on line {ln}"
            );
        }

        // Subsequent idle sync should report no changes.
        assert!(!wb.sync_external_changes().any_change());

        // 3. Unsaved dirty edits must NOT be silently overwritten when disk changes externally.
        wb.type_text("// unsaved\n").unwrap();
        assert!(wb.active_tab().unwrap().doc.dirty);
        let pop_st = Command::new("git")
            .args(["stash", "pop", "-q"])
            .current_dir(&dir)
            .status()
            .unwrap();
        assert!(pop_st.success(), "git stash pop failed");

        let conflict_report = wb.sync_external_changes();
        assert!(conflict_report.reloaded_tabs.is_empty());
        assert_eq!(
            conflict_report.dirty_conflicts,
            vec!["order.php".to_string()]
        );
        assert!(wb
            .active_tab()
            .unwrap()
            .doc
            .buffer
            .to_string()
            .starts_with("// unsaved\n"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_save_all_dirty_tabs_split_and_keymap_overrides_work() {
        let dir = std::env::temp_dir().join(format!(
            "glcode-autosave-keymap-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn alpha() {}\n").unwrap();
        std::fs::write(dir.join("b.rs"), "fn beta() {}\n").unwrap();

        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        wb.open_file("a.rs", Some(1)).unwrap();
        wb.type_text("// edit a\n").unwrap();
        wb.open_file("b.rs", Some(1)).unwrap();
        wb.type_text("// edit b\n").unwrap();

        assert!(wb.open_tabs.iter().all(|t| t.doc.dirty));
        let report = wb.save_all_dirty_files();
        assert_eq!(report.saved.len(), 2);
        assert!(report.failed.is_empty());
        assert!(wb.open_tabs.iter().all(|t| !t.doc.dirty));
        assert!(std::fs::read_to_string(dir.join("a.rs"))
            .unwrap()
            .starts_with("// edit a\n"));
        assert!(std::fs::read_to_string(dir.join("b.rs"))
            .unwrap()
            .starts_with("// edit b\n"));

        // Split vertical, horizontal, and unsplit actions
        wb.dispatch_action("glcode.splitVertical");
        assert_eq!(
            wb.layout.editor_split,
            crate::layout::SplitOrientation::Vertical
        );
        assert!(wb.secondary_tab.is_some());
        wb.dispatch_action("glcode.splitHorizontal");
        assert_eq!(
            wb.layout.editor_split,
            crate::layout::SplitOrientation::Horizontal
        );
        wb.dispatch_action("glcode.unsplit");
        assert_eq!(
            wb.layout.editor_split,
            crate::layout::SplitOrientation::Single
        );
        assert!(wb.secondary_tab.is_none());

        // Custom keymap override + conflict clearing + reset + TOML roundtrip
        wb.set_keymap_override("glcode.saveFile", "Ctrl+Shift+L", true);
        assert_eq!(
            wb.keymap.shortcut_for("glcode.saveFile"),
            Some("Ctrl+Shift+L")
        );
        assert!(wb.keymap.is_customized("glcode.saveFile"));
        // Reassign Ctrl+D (originally duplicateLine) to saveFile -> conflict cleared
        wb.set_keymap_override("glcode.saveFile", "Ctrl+D", true);
        assert_eq!(wb.keymap.resolve("Ctrl+D"), Some("glcode.saveFile"));
        assert_eq!(wb.keymap.shortcut_for("glcode.duplicateLine"), None);

        let settings_path = dir.join("user-settings.toml");
        wb.settings.save_to(&settings_path).unwrap();
        let reloaded = glcode_core::settings::Settings::load_layered(Some(&settings_path), None);
        let reloaded_km = glcode_core::keymaps::Keymap::with_overrides(
            glcode_core::keymaps::KeymapPreset::parse(&reloaded.keymap),
            &reloaded.keymap_overrides,
        );
        assert_eq!(reloaded_km.resolve("Ctrl+D"), Some("glcode.saveFile"));
        assert_eq!(reloaded_km.shortcut_for("glcode.duplicateLine"), None);

        wb.reset_all_keymap_overrides();
        assert!(wb.settings.keymap_overrides.is_empty());
        assert_eq!(wb.keymap.shortcut_for("glcode.saveFile"), Some("Ctrl+S"));
        assert_eq!(
            wb.keymap.shortcut_for("glcode.duplicateLine"),
            Some("Ctrl+D")
        );

        // Concurrent WAL SQLite access simulating multiple open IDE windows
        let db_path = dir.join("shared-state.sqlite");
        let db1 = glcode_core::state::WorkspaceStateDb::open(&db_path).unwrap();
        let db2 = glcode_core::state::WorkspaceStateDb::open(&db_path).unwrap();
        db1.record_recent_project(&dir.join("proj1")).unwrap();
        db2.record_recent_project(&dir.join("proj2")).unwrap();
        let recents = db1.list_recent_projects(10).unwrap();
        assert_eq!(recents.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn embedded_app_icon_is_valid_512x512_png() {
        let bytes = include_bytes!("../assets/glcode-icon.png");
        assert!(bytes.len() > 24);
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&bytes[12..16], b"IHDR");
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        assert_eq!((w, h), (512, 512));
    }

    #[test]
    fn tab_drop_index_computation_all_cases() {
        use crate::workbench::compute_tab_drop_index;

        // 4 tabs: [0, 1, 2, 3]
        assert_eq!(compute_tab_drop_index(0, 2, false, 4), 1); // drag 0 before 2 -> [1, 0, 2, 3]
        assert_eq!(compute_tab_drop_index(0, 2, true, 4), 2); // drag 0 after 2 -> [1, 2, 0, 3]
        assert_eq!(compute_tab_drop_index(0, 3, true, 4), 3); // drag 0 to end -> [1, 2, 3, 0]
        assert_eq!(compute_tab_drop_index(3, 1, false, 4), 1); // drag 3 before 1 -> [0, 3, 1, 2]
        assert_eq!(compute_tab_drop_index(3, 1, true, 4), 2); // drag 3 after 1 -> [0, 1, 3, 2]
        assert_eq!(compute_tab_drop_index(2, 0, false, 4), 0); // drag 2 to front -> [2, 0, 1, 3]
                                                               // Adjacent no-ops & self-drop
        assert_eq!(compute_tab_drop_index(1, 2, false, 4), 1);
        assert_eq!(compute_tab_drop_index(2, 1, true, 4), 2);
        assert_eq!(compute_tab_drop_index(1, 1, false, 4), 1);
        assert_eq!(compute_tab_drop_index(1, 1, true, 4), 1);
        // Single tab
        assert_eq!(compute_tab_drop_index(0, 0, true, 1), 0);
    }

    /// A search stays on the file it was started in (#43) while a pane shows it, and follows
    /// an edit there; in one pane it follows the active tab. Jumping and replacing always use
    /// the active tab's matches.
    #[test]
    fn in_file_find_stays_on_the_searched_pane_file() {
        let dir = std::env::temp_dir().join(format!("glcode-split-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.go"), "package a\n").unwrap();
        std::fs::write(dir.join("b.go"), "package b\nfunc onlyInB() {}\n").unwrap();
        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        wb.open_file("a.go", None).unwrap();
        wb.open_file("b.go", None).unwrap();
        wb.active_tab = 0;
        wb.dispatch_action("glcode.splitVertical");
        wb.secondary_tab = Some(1);
        let both = [0, 1];
        let opts = glcode_editor::DocumentFindOptions::default();

        // Search in the split pane, as `run_in_split` does, then hand the primary its tab back.
        wb.active_tab = 1;
        wb.update_in_file_find("onlyInB", opts.clone());
        wb.active_tab = 0;
        assert!(!wb.refresh_in_file_matches_if_stale(&both));
        assert_eq!(wb.in_file_matches_for(&wb.open_tabs[1]).len(), 1);
        assert!(wb.current_in_file_matches().is_empty());

        // An edit in the split pane's file is searched again there.
        wb.active_tab = 1;
        wb.type_text("onlyInB ").unwrap();
        wb.active_tab = 0;
        assert!(wb.refresh_in_file_matches_if_stale(&both));
        assert_eq!(wb.in_file_matches_for(&wb.open_tabs[1]).len(), 2);

        // A search in the primary pane stays there while the split pane is edited, and a jump in
        // the primary pane uses its own matches, never the split pane's offsets.
        wb.update_in_file_find("package", opts.clone());
        wb.active_tab = 1;
        wb.type_text("x").unwrap();
        assert!(!wb.refresh_in_file_matches_if_stale(&both));
        wb.active_tab = 0;
        assert_eq!(wb.jump_in_file_match(true), Some((1, 1)));
        assert_eq!(wb.open_tabs[0].doc.cursors.primary().end(), "package".len());

        // Matches of the split pane's file are not used for a jump in the primary pane.
        wb.active_tab = 1;
        wb.update_in_file_find("onlyInB", opts.clone());
        wb.active_tab = 0;
        assert_eq!(wb.jump_in_file_match(true), None);

        // Without a split, the search follows the active tab.
        wb.dispatch_action("glcode.unsplit");
        wb.active_tab = 1;
        wb.update_in_file_find("package", opts);
        wb.active_tab = 0;
        assert!(wb.refresh_in_file_matches_if_stale(&[0]));
        assert_eq!(wb.current_in_file_matches().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn editor_tab_reorder_and_minimap_toggle() {
        let dir = std::env::temp_dir().join(format!("glcode-tab-mm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(dir.join("b.rs"), "fn b() {}\n").unwrap();
        std::fs::write(dir.join("c.rs"), "fn c() {}\n").unwrap();

        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        wb.open_file("a.rs", None).unwrap();
        wb.open_file("b.rs", None).unwrap();
        wb.open_file("c.rs", None).unwrap();
        wb.active_tab = 0; // a.rs
        wb.secondary_tab = Some(2); // c.rs

        // Move a.rs (0) to end (2): order becomes [b.rs, c.rs, a.rs]
        assert!(wb.move_tab(0, 2));
        let paths: Vec<&str> = wb.open_tabs.iter().map(|t| t.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["b.rs", "c.rs", "a.rs"]);
        assert_eq!(wb.open_tabs[wb.active_tab].rel_path, "a.rs");
        assert_eq!(wb.open_tabs[wb.secondary_tab.unwrap()].rel_path, "c.rs");

        // Move a.rs (2) before b.rs (0): order becomes [a.rs, b.rs, c.rs]
        assert!(wb.move_tab(2, 0));
        let paths: Vec<&str> = wb.open_tabs.iter().map(|t| t.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["a.rs", "b.rs", "c.rs"]);
        assert_eq!(wb.open_tabs[wb.active_tab].rel_path, "a.rs");
        assert_eq!(wb.open_tabs[wb.secondary_tab.unwrap()].rel_path, "c.rs");

        // Move middle tab b.rs (1) after c.rs (2): order becomes [a.rs, c.rs, b.rs]
        assert!(wb.move_tab(1, 2));
        let paths: Vec<&str> = wb.open_tabs.iter().map(|t| t.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["a.rs", "c.rs", "b.rs"]);
        assert_eq!(wb.open_tabs[wb.active_tab].rel_path, "a.rs");
        assert_eq!(wb.open_tabs[wb.secondary_tab.unwrap()].rel_path, "c.rs");

        // No-op & out-of-bounds
        assert!(!wb.move_tab(1, 1));
        assert!(!wb.move_tab(9, 0));

        // Minimap toggle, action dispatch, keymap & clean-room SVG icon
        assert_eq!(wb.keymap.resolve("Alt+M"), Some("glcode.toggleMinimap"));
        let svg = crate::icons::IconId::Minimap.svg("#ffffff");
        assert!(svg.starts_with("<svg") && svg.contains("</svg>"));

        let initial = wb.settings.editor.minimap;
        assert_eq!(wb.toggle_minimap(), !initial);
        assert_eq!(wb.settings.editor.minimap, !initial);
        wb.dispatch_action("glcode.toggleMinimap");
        assert_eq!(wb.settings.editor.minimap, initial);
        wb.set_minimap_enabled(false);
        assert!(!wb.settings.editor.minimap);
        wb.set_minimap_enabled(true);
        assert!(wb.settings.editor.minimap);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renaming_an_open_file_drops_what_servers_reported_for_the_old_path() {
        use glcode_core::linters::{Diagnostic, DiagnosticSeverity};
        let dir =
            std::env::temp_dir().join(format!("glcode-rename-diags-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("src/util.go"),
            "package main\n\nfunc helper() {}\n",
        )
        .unwrap();
        std::fs::write(dir.join("main.go"), "package main\n").unwrap();
        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        wb.open_file("src/util.go", None).unwrap();

        let problem = |rel: &str| Diagnostic {
            rel_path: rel.into(),
            line: 3,
            column: 6,
            severity: DiagnosticSeverity::Error,
            code: None,
            source: "gopls".into(),
            message: "helper redeclared in this block".into(),
            quick_fix_hint: None,
        };
        wb.diagnostics = vec![problem("src/util.go"), problem("main.go")];
        wb.active_tab_mut()
            .unwrap()
            .doc
            .diagnostics
            .push(glcode_editor::EditorDiagnostic {
                start_line: 2,
                start_col: 5,
                end_line: 2,
                end_col: 11,
                severity: glcode_editor::DiagnosticSeverity::Error,
                message: "helper redeclared in this block".into(),
                source: Some("gopls".into()),
                code: None,
            });

        // Moving the directory moves the open file; its problems belonged to the old path.
        wb.rename_entry("src", "lib").unwrap();
        let tab = wb.active_tab().unwrap();
        assert_eq!(tab.rel_path, "lib/util.go");
        assert!(tab.doc.diagnostics.is_empty());
        let left: Vec<&str> = wb.diagnostics.iter().map(|d| d.rel_path.as_str()).collect();
        assert_eq!(left, ["main.go"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_settings_read_the_project_file_only_once_trusted() {
        use crate::workbench::trusted_settings_root;
        use glcode_core::state::WorkspaceStateDb;
        let dir = std::env::temp_dir().join(format!(
            "glcode-startup-settings-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let canonical = dir.canonicalize().unwrap();

        // Without a project file the state database stays closed.
        assert_eq!(
            trusted_settings_root(&dir, || panic!("opened the state database")),
            None
        );

        std::fs::create_dir_all(dir.join(".glcode")).unwrap();
        std::fs::write(
            dir.join(".glcode/settings.toml"),
            "theme = \"paper-daylight\"\n",
        )
        .unwrap();
        let untrusted = WorkspaceStateDb::open_in_memory().unwrap();
        assert_eq!(trusted_settings_root(&dir, || Some(untrusted)), None);
        assert_eq!(trusted_settings_root(&dir, || None), None);

        let trusted = WorkspaceStateDb::open_in_memory().unwrap();
        trusted.set_trusted(&canonical, true).unwrap();
        assert_eq!(
            trusted_settings_root(&dir, || Some(trusted)),
            Some(canonical)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn font_zoom_stays_in_range_and_project_settings_are_reported() {
        use crate::workbench::{FONT_SIZE_MAX, FONT_SIZE_MIN};
        let dir =
            std::env::temp_dir().join(format!("glcode-font-zoom-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".glcode")).unwrap();
        std::fs::write(
            dir.join(".glcode/settings.toml"),
            "[editor]\nline_height = 1.8\n",
        )
        .unwrap();
        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();

        // Restricted Mode does not apply the project's file, so it sets nothing.
        assert!(wb.project_setting_keys().is_empty());
        wb.trust_current_project();
        assert_eq!(wb.settings.editor.line_height, 1.8);
        assert_eq!(
            wb.project_setting_keys().into_iter().collect::<Vec<_>>(),
            ["editor.line_height"]
        );

        assert_eq!(
            wb.keymap.resolve("Alt+Shift+."),
            Some("glcode.increaseFontSize")
        );
        assert_eq!(
            wb.keymap.resolve("Alt+Shift+,"),
            Some("glcode.decreaseFontSize")
        );
        wb.settings.editor.font_size = 13.0;
        wb.settings.terminal.font_size = 12.5;
        wb.zoom_font(2);
        assert_eq!(wb.editor_font_size(), 15.0);
        assert_eq!(wb.terminal_font_size(), 14.5);
        let terminal_family = wb.settings.terminal.font_family.clone();
        assert_eq!(wb.terminal_font(), (terminal_family.as_str(), 14.5));
        wb.settings.terminal.use_editor_font = true;
        let editor_family = wb.settings.editor.font_family.clone();
        assert_eq!(wb.terminal_font(), (editor_family.as_str(), 15.0));
        wb.settings.terminal.use_editor_font = false;
        assert_eq!(wb.status_message, "Font size: 15");
        // Zooming past a limit does not pile up steps that the way back has to undo.
        wb.zoom_font(-100);
        assert_eq!(wb.editor_font_size(), FONT_SIZE_MIN);
        wb.zoom_font(1);
        assert_eq!(wb.editor_font_size(), FONT_SIZE_MIN + 1.0);
        wb.zoom_font(1000);
        assert_eq!(wb.editor_font_size(), FONT_SIZE_MAX);
        // A new size in the settings does not swallow the next step back from a limit.
        wb.settings.editor.font_size = 20.0;
        wb.zoom_font(-1);
        assert_eq!(wb.editor_font_size(), FONT_SIZE_MAX - 1.0);
        wb.reset_font_zoom();
        assert_eq!(wb.editor_font_size(), 20.0);
        // A size above the limit counts as the limit, so one step is one pixel.
        wb.settings.editor.font_size = 100.0;
        wb.zoom_font(-1);
        assert_eq!(wb.editor_font_size(), FONT_SIZE_MAX - 1.0);
        assert_eq!(wb.terminal_font_size(), 11.5);
        wb.settings.editor.font_size = 13.0;
        wb.reset_font_zoom();
        assert_eq!(wb.editor_font_size(), 13.0);
        assert_eq!(wb.terminal_font_size(), 12.5);
        // A size that the settings file holds but the editor cannot use falls back to the default.
        wb.settings.editor.font_size = 0.0;
        assert_eq!(wb.editor_font_size(), 13.0);

        // Unit tests have no user settings file; the running settings still change.
        wb.edit_user_settings(|s| s.editor.tab_size = 2).unwrap();
        assert_eq!(wb.settings.editor.tab_size, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_gutter_diff_recompute_and_single_hunk_rollback_with_undo() {
        use std::process::Command;

        let dir = std::env::temp_dir().join(format!(
            "glcode-gutter-hunk-rollback-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let run_git = |args: &[&str]| {
            let st = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .expect("git must be installed");
            assert!(st.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "test@glcode.dev"]);
        run_git(&["config", "user.name", "GLCode Test"]);

        let head_src = "line1\nline2\nline3\nline4\nline5\n";
        std::fs::write(dir.join("demo.txt"), head_src).unwrap();
        run_git(&["add", "demo.txt"]);
        run_git(&["commit", "-q", "-m", "init"]);

        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        wb.open_file("demo.txt", Some(1)).unwrap();
        assert!(wb.active_tab().unwrap().gutter_diff.is_empty());
        assert_eq!(
            wb.active_tab().unwrap().vcs_base_text.as_deref(),
            Some(head_src)
        );

        // 1. Live unsaved edits: modify line2, add two lines after line4, without saving!
        let edited_1 = "line1\nline2_mod\nline3\nline4\nadded_a\nadded_b\nline5\n";
        {
            let tab = wb.active_tab_mut().unwrap();
            let len = tab.doc.buffer.to_string().len();
            tab.doc
                .apply_edits(
                    "edit1",
                    vec![glcode_editor::TextEdit::new(0, len, edited_1)],
                    1,
                )
                .unwrap();
        }
        wb.recompute_active_gutter_diff();
        let hunks = wb.active_tab().unwrap().gutter_diff.clone();
        assert_eq!(hunks.len(), 2, "expected Modified + Added hunks: {hunks:?}");
        assert_eq!(hunks[0].kind, glcode_vcs::GutterChangeKind::Modified);
        assert_eq!(
            wb.gutter_hunk_old_lines(0, &hunks[0]),
            vec!["line2".to_string()]
        );
        assert_eq!(hunks[1].kind, glcode_vcs::GutterChangeKind::Added);
        assert!(wb.gutter_hunk_old_lines(0, &hunks[1]).is_empty());

        // Rollback ONLY the Added hunk (index 1); Modified hunk must stay intact!
        assert!(wb.rollback_gutter_hunk(0, 1).unwrap());
        assert_eq!(
            wb.active_tab().unwrap().doc.buffer.to_string(),
            "line1\nline2_mod\nline3\nline4\nline5\n"
        );
        assert_eq!(wb.active_tab().unwrap().gutter_diff.len(), 1);
        assert_eq!(
            wb.active_tab().unwrap().gutter_diff[0].kind,
            glcode_vcs::GutterChangeKind::Modified
        );

        // Rollback the Modified hunk -> buffer matches HEAD cleanly!
        assert!(wb.rollback_gutter_hunk(0, 0).unwrap());
        assert_eq!(wb.active_tab().unwrap().doc.buffer.to_string(), head_src);
        assert!(wb.active_tab().unwrap().gutter_diff.is_empty());

        // Ctrl+Z Undo must bring back the rolled-back Modified hunk!
        assert!(wb.undo().unwrap());
        wb.recompute_active_gutter_diff();
        assert_eq!(
            wb.active_tab().unwrap().doc.buffer.to_string(),
            "line1\nline2_mod\nline3\nline4\nline5\n"
        );
        assert_eq!(wb.active_tab().unwrap().gutter_diff.len(), 1);

        // 2. Deleted hunks: top (line1), middle (line3), and bottom (line5)
        let deleted_all_3 = "line2\nline4\n";
        {
            let tab = wb.active_tab_mut().unwrap();
            let len = tab.doc.buffer.to_string().len();
            tab.doc
                .apply_edits(
                    "del3",
                    vec![glcode_editor::TextEdit::new(0, len, deleted_all_3)],
                    2,
                )
                .unwrap();
        }
        wb.recompute_active_gutter_diff();
        let del_hunks = wb.active_tab().unwrap().gutter_diff.clone();
        assert_eq!(
            del_hunks.len(),
            3,
            "expected 3 Deleted hunks: {del_hunks:?}"
        );
        assert!(del_hunks
            .iter()
            .all(|h| h.kind == glcode_vcs::GutterChangeKind::Deleted));
        assert_eq!(wb.gutter_hunk_old_lines(0, &del_hunks[0]), vec!["line1"]);
        assert_eq!(wb.gutter_hunk_old_lines(0, &del_hunks[1]), vec!["line3"]);
        assert_eq!(wb.gutter_hunk_old_lines(0, &del_hunks[2]), vec!["line5"]);

        // Rollback middle deletion (line3) first
        assert!(wb.rollback_gutter_hunk(0, 1).unwrap());
        assert_eq!(
            wb.active_tab().unwrap().doc.buffer.to_string(),
            "line2\nline3\nline4\n"
        );
        // Rollback top deletion (line1)
        assert!(wb.rollback_gutter_hunk(0, 0).unwrap());
        assert_eq!(
            wb.active_tab().unwrap().doc.buffer.to_string(),
            "line1\nline2\nline3\nline4\n"
        );
        // Rollback bottom deletion (line5)
        assert!(wb.rollback_gutter_hunk(0, 0).unwrap());
        assert_eq!(wb.active_tab().unwrap().doc.buffer.to_string(), head_src);
        assert!(wb.active_tab().unwrap().gutter_diff.is_empty());

        // ArrowUp / ArrowDown clean-room SVGs valid
        assert!(crate::icons::IconId::ArrowUp.svg("#fff").contains("</svg>"));
        assert!(crate::icons::IconId::ArrowDown
            .svg("#fff")
            .contains("</svg>"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_fs_and_git_changes_update_file_tree_and_changed_files_without_restart() {
        use std::process::Command;

        let dir =
            std::env::temp_dir().join(format!("glcode-tree-sync-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.go"), "package main\nfunc main() {}\n").unwrap();
        std::fs::write(dir.join("sub/b.go"), "package sub\nfunc B() {}\n").unwrap();
        std::fs::write(dir.join("logo.png"), b"\x89PNG\r\n\x1a\n\0\0\0v1").unwrap();

        let run_git = |args: &[&str]| {
            let st = Command::new("git")
                .args(args)
                .current_dir(&dir)
                .status()
                .expect("git must be installed");
            assert!(st.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "test@glcode.dev"]);
        run_git(&["config", "user.name", "GLCode Test"]);
        run_git(&["add", "."]);
        run_git(&["commit", "-q", "-m", "initial"]);

        let mut wb = WorkbenchState::open_workspace(&dir).unwrap();
        assert!(wb.git_status.is_empty());
        assert!(wb.visible_tree_files().contains(&"a.go".to_string()));
        assert!(wb.visible_tree_files().contains(&"sub/b.go".to_string()));
        assert!(!wb.open_tabs.iter().any(|t| t.rel_path == "sub/b.go"));

        // 1. Externally create a new file (not open in any tab) + empty folder.
        std::fs::write(
            dir.join("sub/created.go"),
            "package sub\nfunc NewOne() {}\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("empty_dir")).unwrap();
        let rep1 = wb.sync_external_changes();
        assert!(rep1.fs_changed, "new file/dir must mark fs_changed");
        assert!(rep1.git_changed, "new untracked file must mark git_changed");
        assert!(wb
            .visible_tree_files()
            .contains(&"sub/created.go".to_string()));
        assert!(wb.index.empty_dirs().iter().any(|d| d == "empty_dir"));
        wb.project_tree_mode = ProjectTreeMode::Changed;
        assert_eq!(wb.visible_tree_files(), vec!["sub/created.go".to_string()]);

        // 2. Externally modify an UNOPENED tracked file (`sub/b.go`).
        std::fs::write(
            dir.join("sub/b.go"),
            "package sub\nfunc B() { println(\"edited\") }\n",
        )
        .unwrap();
        let rep2 = wb.sync_external_changes();
        assert!(rep2.fs_changed);
        assert!(rep2.git_changed);
        let changed = wb.visible_tree_files();
        assert!(changed.contains(&"sub/b.go".to_string()));
        assert!(changed.contains(&"sub/created.go".to_string()));

        // 3. Externally stage `sub/b.go` via git CLI.
        run_git(&["add", "sub/b.go"]);
        let rep3 = wb.sync_external_changes();
        assert!(rep3.git_changed);
        let b_st = wb.git_status.iter().find(|s| s.path == "sub/b.go").unwrap();
        assert!(b_st.is_staged && !b_st.is_unstaged);

        // 4. Externally delete untracked file & restore tracked file.
        std::fs::remove_file(dir.join("sub/created.go")).unwrap();
        run_git(&["reset", "-q", "HEAD", "sub/b.go"]);
        run_git(&["checkout", "--", "sub/b.go"]);
        let rep4 = wb.sync_external_changes();
        assert!(rep4.fs_changed || rep4.git_changed);
        assert!(wb.git_status.is_empty());
        assert!(wb.visible_tree_files().is_empty());
        wb.project_tree_mode = ProjectTreeMode::Files;
        assert!(!wb
            .visible_tree_files()
            .contains(&"sub/created.go".to_string()));

        // 5. Externally modify a tracked binary file (skipped by text indexer, tracked by Git).
        std::fs::write(dir.join("logo.png"), b"\x89PNG\r\n\x1a\n\0\0\0v2_modified").unwrap();
        let rep5 = wb.sync_external_changes();
        assert!(rep5.git_changed);
        assert!(wb.git_status.iter().any(|s| s.path == "logo.png"));

        // 6. Manual `Ctrl+Alt+Y` ("Reload All from Disk" / Synchronize) unconditionally refreshes everything.
        std::fs::write(dir.join("manual.go"), "package main\nfunc Manual() {}\n").unwrap();
        assert!(wb.handle_shortcut("Ctrl+Alt+Y").is_some());
        assert!(wb.visible_tree_files().contains(&"manual.go".to_string()));
        wb.project_tree_mode = ProjectTreeMode::Changed;
        assert!(wb.visible_tree_files().contains(&"manual.go".to_string()));

        // 7. Subsequent idle sync reports no changes.
        assert!(!wb.sync_external_changes().any_change());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_monorepo_workspace_maps_git_changed_files_and_late_git_init() {
        use std::process::Command;

        // Part A: Workspace opened on a subdirectory of a parent Git repo.
        let repo_dir =
            std::env::temp_dir().join(format!("glcode-monorepo-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo_dir);
        let api_dir = repo_dir.join("services/api");
        let web_dir = repo_dir.join("services/web");
        std::fs::create_dir_all(&api_dir).unwrap();
        std::fs::create_dir_all(&web_dir).unwrap();
        std::fs::write(
            api_dir.join("handler.go"),
            "package api\nfunc Handle() {}\n",
        )
        .unwrap();
        std::fs::write(web_dir.join("app.ts"), "export const v = 1;\n").unwrap();

        let run_git = |cwd: &Path, args: &[&str]| {
            let st = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .status()
                .expect("git must be installed");
            assert!(st.success(), "git {args:?} failed");
        };
        run_git(&repo_dir, &["init", "-q"]);
        run_git(&repo_dir, &["config", "user.email", "test@glcode.dev"]);
        run_git(&repo_dir, &["config", "user.name", "GLCode Test"]);
        run_git(&repo_dir, &["add", "."]);
        run_git(&repo_dir, &["commit", "-q", "-m", "init monorepo"]);

        let mut wb = WorkbenchState::open_workspace(&api_dir).unwrap();
        std::fs::write(
            api_dir.join("handler.go"),
            "package api\nfunc Handle() { /* changed */ }\n",
        )
        .unwrap();
        std::fs::write(web_dir.join("app.ts"), "export const v = 2;\n").unwrap();
        let rep = wb.sync_external_changes();
        assert!(rep.git_changed);

        assert_eq!(
            wb.workspace_rel_from_git_path("services/api/handler.go")
                .as_deref(),
            Some("handler.go")
        );
        assert_eq!(wb.workspace_rel_from_git_path("services/web/app.ts"), None);
        wb.project_tree_mode = ProjectTreeMode::Changed;
        assert_eq!(wb.visible_tree_files(), vec!["handler.go".to_string()]);
        let _ = std::fs::remove_dir_all(&repo_dir);

        // Part B: Running `git init` after opening a non-Git workspace is picked up without restart.
        let fresh_dir =
            std::env::temp_dir().join(format!("glcode-late-git-init-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&fresh_dir);
        std::fs::create_dir_all(&fresh_dir).unwrap();
        std::fs::write(fresh_dir.join("main.rs"), "fn main() {}\n").unwrap();

        let mut wb2 = WorkbenchState::open_workspace(&fresh_dir).unwrap();
        assert!(wb2.git_repo.is_none());
        run_git(&fresh_dir, &["init", "-q"]);
        let rep_init = wb2.sync_external_changes();
        assert!(rep_init.git_changed);
        assert!(wb2.git_repo.is_some());
        assert!(wb2.git_status.iter().any(|s| s.path == "main.rs"));

        let _ = std::fs::remove_dir_all(&fresh_dir);
    }

    #[test]
    fn custom_project_title_persists_and_removes_from_recent_list() {
        let base = std::env::temp_dir().join(format!("glcode-title-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let proj = base.join("go-template");
        let db_path = base.join("state.sqlite");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::write(
            proj.join("go.mod"),
            "module example.com/billing\n\ngo 1.22\n",
        )
        .unwrap();
        std::fs::write(proj.join("main.go"), "package main\nfunc main() {}\n").unwrap();

        let db1 = glcode_core::state::WorkspaceStateDb::open(&db_path).unwrap();
        let mut wb = WorkbenchState::open_workspace_with_state_db(&proj, db1).unwrap();
        assert_eq!(wb.detection.name, "go-template");
        assert_eq!(wb.custom_project_title, None);

        // Set custom title -> updates detection.name immediately and persists in SQLite.
        let updated = wb.set_project_title(Some("Billing Service")).unwrap();
        assert_eq!(updated, "Billing Service");
        assert_eq!(wb.detection.name, "Billing Service");
        assert_eq!(wb.custom_project_title.as_deref(), Some("Billing Service"));

        // Reopen workspace -> custom title is restored automatically.
        let db2 = glcode_core::state::WorkspaceStateDb::open(&db_path).unwrap();
        let mut wb2 = WorkbenchState::open_workspace_with_state_db(&proj, db2).unwrap();
        assert_eq!(wb2.detection.name, "Billing Service");
        assert_eq!(wb2.default_project_name, "go-template");
        assert_eq!(wb2.custom_project_title.as_deref(), Some("Billing Service"));

        // Reset title -> reverts to folder name.
        let reset = wb2.set_project_title(None).unwrap();
        assert_eq!(reset, "go-template");
        assert_eq!(wb2.detection.name, "go-template");
        assert_eq!(wb2.custom_project_title, None);

        // Remove from recent projects list (does not touch files on disk).
        let canonical = wb2.workspace_root.clone();
        assert!(wb2.state_db.remove_recent_project(&canonical).unwrap());
        let recents = wb2.state_db.list_recent_projects(200).unwrap();
        assert!(!recents
            .iter()
            .any(|r| r.path == canonical.to_string_lossy()));
        assert!(proj.join("main.go").is_file());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn editor_tab_pinning_grouping_dnd_and_layout_persistence() {
        let base =
            std::env::temp_dir().join(format!("glcode-tab-groups-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("ws");
        let db_path = base.join("state.sqlite");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "fn a() {}\n").unwrap();
        std::fs::write(dir.join("b.rs"), "fn b() {}\n").unwrap();
        std::fs::write(dir.join("c.rs"), "fn c() {}\n").unwrap();
        std::fs::write(dir.join("d.rs"), "fn d() {}\n").unwrap();

        let svg = crate::icons::IconId::Pin.svg("#ffffff");
        assert!(svg.starts_with("<svg") && svg.contains("</svg>"));

        let db1 = glcode_core::state::WorkspaceStateDb::open(&db_path).unwrap();
        let mut wb = WorkbenchState::open_workspace_with_state_db(&dir, db1).unwrap();
        wb.open_file("a.rs", None).unwrap();
        wb.open_file("b.rs", None).unwrap();
        wb.open_file("c.rs", None).unwrap();
        wb.open_file("d.rs", None).unwrap();

        // Pin `c.rs` -> moves to front of ungrouped tabs while active tab (`d.rs`) stays active.
        let c_idx = wb
            .open_tabs
            .iter()
            .position(|t| t.rel_path == "c.rs")
            .unwrap();
        assert_eq!(wb.toggle_pin_tab(c_idx), Some(true));
        assert_eq!(wb.open_tabs[0].rel_path, "c.rs");
        assert!(wb.open_tabs[0].pinned);
        assert_eq!(wb.active_tab().unwrap().rel_path, "d.rs");

        // Create colored group "Backend" on `b.rs` and add `d.rs` to it.
        let b_idx = wb
            .open_tabs
            .iter()
            .position(|t| t.rel_path == "b.rs")
            .unwrap();
        let gid = wb
            .create_tab_group(b_idx, "Backend", Some("#3FB6A8"))
            .unwrap();
        let d_idx = wb
            .open_tabs
            .iter()
            .position(|t| t.rel_path == "d.rs")
            .unwrap();
        assert!(wb.assign_tab_to_group(d_idx, &gid));

        // Verify group members are contiguous, rename/recolor/collapse work, and opening expands.
        let members = wb.tab_indices_in_group(&gid);
        assert_eq!(members.len(), 2);
        assert_eq!(members[1], members[0] + 1);
        assert!(wb.rename_tab_group(&gid, "API Core"));
        assert!(wb.recolor_tab_group(&gid, "#9A6FE0"));
        assert_eq!(wb.toggle_tab_group_collapsed(&gid), Some(true));
        wb.open_file("d.rs", None).unwrap();
        assert!(
            !wb.tab_groups
                .iter()
                .find(|g| g.id == gid)
                .unwrap()
                .collapsed
        );

        // Save layout and verify pinned tab + tab group + group assignments restore on reopen.
        wb.save_workspace_layout();
        let db2 = glcode_core::state::WorkspaceStateDb::open(&db_path).unwrap();
        let wb_reopened = WorkbenchState::open_workspace_with_state_db(&dir, db2).unwrap();
        assert!(wb_reopened
            .open_tabs
            .iter()
            .any(|t| t.rel_path == "c.rs" && t.pinned));
        let restored_group = wb_reopened
            .tab_groups
            .iter()
            .find(|g| g.name == "API Core" && g.color == "#9A6FE0")
            .expect("tab group must be restored");
        assert_eq!(
            wb_reopened.tab_indices_in_group(&restored_group.id).len(),
            2
        );

        // Test drag into group, remove from group, ungroup, and close_tab active index tracking.
        let a_idx = wb
            .open_tabs
            .iter()
            .position(|t| t.rel_path == "a.rs")
            .unwrap();
        let grp_pos = wb.tab_indices_in_group(&gid)[0];
        assert!(wb.move_tab_with_group(a_idx, grp_pos, Some(Some(gid.clone()))));
        assert_eq!(wb.tab_indices_in_group(&gid).len(), 3);
        let a_in_grp = wb
            .open_tabs
            .iter()
            .position(|t| t.rel_path == "a.rs")
            .unwrap();
        assert!(wb.remove_tab_from_group(a_in_grp));
        assert_eq!(wb.tab_indices_in_group(&gid).len(), 2);
        assert!(wb.ungroup_tab_group(&gid));
        assert!(wb.tab_groups.is_empty());

        // Closing a tab before active_tab keeps active_tab pointing to the same file.
        wb.open_file("d.rs", None).unwrap();
        let active_before = wb.active_tab().unwrap().rel_path.clone();
        assert!(wb.active_tab > 0);
        wb.close_tab(0);
        assert_eq!(wb.active_tab().unwrap().rel_path, active_before);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn workspace_load_progress_locale_run_configs_and_db_workflow() {
        use glcode_core::l10n::Locale;
        use glcode_core::run_config::RunConfiguration;
        use glcode_core::security::current_process_memory;
        use glcode_db::ConnectionConfig;

        let base =
            std::env::temp_dir().join(format!("glcode-four-features-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(
            base.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(base.join("src")).unwrap();
        std::fs::write(
            base.join("src/main.rs"),
            "fn main() { println!(\"hi\"); }\n",
        )
        .unwrap();

        // 1. Progress-reporting workspace load + startup timing + process memory metric
        let mut stages: Vec<(f64, &'static str)> = Vec::new();
        let mut wb = WorkbenchState::open_workspace_with_progress(&base, |p| {
            stages.push((p.fraction, p.stage_key));
        })
        .unwrap();
        assert!(
            stages.len() >= 6,
            "expected multiple load progress stages, got {stages:?}"
        );
        assert!((stages.last().unwrap().0 - 1.0).abs() < f64::EPSILON);
        assert_eq!(stages.last().unwrap().1, "load-stage-ready");
        for pair in stages.windows(2) {
            assert!(
                pair[0].0 <= pair[1].0,
                "progress fractions must be non-decreasing"
            );
        }
        assert!(wb.startup_load_ms >= 0.0);
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            let mem = current_process_memory().expect("the OS must report process memory");
            assert!(mem.rss_kb > 0);
        }

        // 2. Five-language localization (English default, Uk/De/Fr/Ru selectable & cyclable)
        assert_eq!(wb.l10n.locale(), Locale::En);
        assert_eq!(wb.l10n.t("rc-build-project"), "Build Project");
        wb.set_locale(Locale::Uk);
        assert_eq!(wb.l10n.locale(), Locale::Uk);
        assert_ne!(wb.l10n.t("rc-build-project"), "rc-build-project");
        wb.set_locale(Locale::De);
        assert_eq!(wb.l10n.locale(), Locale::De);
        wb.set_locale(Locale::Fr);
        assert_eq!(wb.l10n.locale(), Locale::Fr);
        wb.set_locale(Locale::Ru);
        assert_eq!(wb.l10n.locale(), Locale::Ru);
        wb.set_locale(Locale::En);
        let mut seen = vec![wb.l10n.locale()];
        for _ in 0..4 {
            wb.toggle_locale();
            seen.push(wb.l10n.locale());
        }
        assert_eq!(
            seen,
            vec![Locale::En, Locale::Ru, Locale::Uk, Locale::De, Locale::Fr]
        );
        wb.toggle_locale();
        assert_eq!(wb.l10n.locale(), Locale::En);

        // 3. JetBrains-style Build & Run configurations (auto-detected + custom CRUD + persistence)
        assert!(
            !wb.auto_run_configs.is_empty(),
            "Cargo project must auto-detect build/run configs"
        );
        let default_build = wb
            .default_build_configuration()
            .expect("must choose a default build target");
        assert!(default_build.is_build_target);

        let mut custom = RunConfiguration::from_template("cargo-build", "Release Binary");
        custom.options.insert("profile".into(), "release".into());
        custom.sync_command_from_options();
        assert!(custom.args.contains(&"--release".to_string()));
        let saved_id = custom.id.clone();
        wb.save_run_configuration(custom).unwrap();
        assert!(wb.is_saved_run_config(&saved_id));
        assert!(base.join(".glcode/run").is_dir());

        // Reload workspace -> custom run configuration is restored from `.glcode/run/*.toml`
        let wb_reloaded = WorkbenchState::open_workspace(&base).unwrap();
        assert!(wb_reloaded.is_saved_run_config(&saved_id));
        wb.delete_run_configuration(&saved_id).unwrap();
        assert!(!wb.is_saved_run_config(&saved_id));

        // 4. JetBrains-style Database workflow (datasource save without plaintext secret + live SQLite query)
        let sqlite_file = base.join("app.db");
        let ds = ConnectionConfig::sqlite(
            "app-sqlite",
            "App SQLite",
            sqlite_file.to_string_lossy().to_string(),
        );
        wb.save_db_datasource(ds, Some("transient-secret".into()))
            .unwrap();
        let saved_json = std::fs::read_to_string(base.join(".glcode/datasources.json")).unwrap();
        assert!(saved_json.contains("app-sqlite"));
        assert!(!saved_json.contains("transient-secret"));

        wb.db_manager.seed_sample_sqlite("app-sqlite").unwrap();
        let schema = wb.db_manager.introspect_schema("app-sqlite").unwrap();
        assert!(schema.tables.iter().any(|t| t.name == "users"));
        let res = wb
            .execute_sql_on("app-sqlite", "SELECT COUNT(*) AS cnt FROM users;")
            .unwrap();
        assert_eq!(res.rows.len(), 1);
        let script_res = wb
            .execute_sql_script_on("app-sqlite", "SELECT 1 AS a; SELECT 2 AS b;")
            .unwrap();
        assert_eq!(script_res.len(), 2);

        // Reopen an untrusted workspace -> the saved datasource is NOT loaded (Restricted Mode:
        // it could reference `env:` secrets and a foreign host).
        let wb_untrusted = WorkbenchState::open_workspace(&base).unwrap();
        assert!(!wb_untrusted
            .db_datasources
            .iter()
            .any(|d| d.id == "app-sqlite"));
        // Reopen the trusted workspace -> the saved datasource is reloaded automatically.
        let trusted_db = glcode_core::state::WorkspaceStateDb::open_in_memory().unwrap();
        trusted_db
            .set_trusted(&base.canonicalize().unwrap(), true)
            .unwrap();
        let wb_db_reopened =
            WorkbenchState::open_workspace_with_state_db(&base, trusted_db).unwrap();
        assert!(wb_db_reopened
            .db_datasources
            .iter()
            .any(|d| d.id == "app-sqlite"));
        wb.remove_db_datasource("app-sqlite").unwrap();
        assert!(!wb.db_datasources.iter().any(|d| d.id == "app-sqlite"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn workbench_manages_bundled_and_local_installed_plugins() {
        use glcode_plugin_host::{HostError, PluginHost, PluginState};

        let base = std::env::temp_dir().join(format!(
            "glcode-plugins-wb-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let plugins_dir = base.join("user-plugins");
        let drop_dir = base.join("downloads");
        std::fs::create_dir_all(&drop_dir).unwrap();
        std::fs::write(base.join("main.go"), "package main\nfunc main() {}\n").unwrap();

        let state_db = glcode_core::state::WorkspaceStateDb::open_in_memory().unwrap();
        let mut wb = WorkbenchState::open_workspace_with_state_db(&base, state_db).unwrap();
        wb.plugins_dir = plugins_dir.clone();

        // 1. All 9 built-in bundled plugins (including Markdown) are present and enabled by default.
        assert_eq!(wb.plugin_counts(), (9, 9));
        assert!(wb.plugin_host.get("glcode.lang.rust").unwrap().builtin);
        assert!(wb.plugin_host.get("glcode.lang.markdown").unwrap().builtin);
        assert!(wb.plugin_host.get("glcode.tool.docker").unwrap().builtin);

        // 2. Disabling and toggling a bundled plugin updates settings.disabled_plugins.
        assert_eq!(
            wb.set_plugin_enabled("glcode.lang.php", false).unwrap(),
            PluginState::Disabled
        );
        assert_eq!(wb.plugin_counts(), (8, 9));
        assert_eq!(
            wb.settings.disabled_plugins,
            vec!["glcode.lang.php".to_string()]
        );
        assert_eq!(
            wb.toggle_plugin("glcode.lang.php").unwrap(),
            PluginState::Enabled
        );
        assert_eq!(wb.plugin_counts(), (9, 9));
        assert!(wb.settings.disabled_plugins.is_empty());

        // 3. Built-in plugins cannot be uninstalled.
        assert!(matches!(
            wb.uninstall_plugin("glcode.lang.go"),
            Err(HostError::CannotUninstallBuiltin(_))
        ));

        // 4. Install a local plugin manifest file into the isolated plugins_dir.
        let toml_path = drop_dir.join("plugin.toml");
        std::fs::write(
            &toml_path,
            r#"
id = "acme.sample.tools"
name = "Acme Sample Tools"
version = "1.0.0"
api_version = "0.1.0"
tier = "declarative"
description = "Local test plugin installed from disk"
author = "Acme"
license = "MIT"

[[contributions.commands]]
id = "acme.hello"
title = "Acme: Say Hello"
category = "Acme"
"#,
        )
        .unwrap();

        let installed_id = wb.install_plugin_from_file(&toml_path, false).unwrap();
        assert_eq!(installed_id, "acme.sample.tools");
        assert_eq!(wb.plugin_counts(), (10, 10));
        let pl = wb.plugin_host.get("acme.sample.tools").unwrap();
        assert!(!pl.builtin);
        // The installer stores canonical paths (on macOS the temp dir is a symlink).
        let plugins_dir_canonical = std::fs::canonicalize(&plugins_dir).unwrap();
        assert!(pl
            .root_dir
            .as_ref()
            .is_some_and(|p| p.starts_with(&plugins_dir_canonical)));

        // Duplicate install without replace_existing returns AlreadyRegistered; with replace_existing updates cleanly.
        assert!(matches!(
            wb.install_plugin_from_file(&toml_path, false),
            Err(HostError::AlreadyRegistered(ref id)) if id == "acme.sample.tools"
        ));
        std::fs::write(
            &toml_path,
            r#"
id = "acme.sample.tools"
name = "Acme Sample Tools"
version = "1.1.0"
api_version = "0.1.0"
tier = "declarative"
description = "Updated version"
"#,
        )
        .unwrap();
        wb.install_plugin_from_file(&toml_path, true).unwrap();
        assert_eq!(
            wb.plugin_host
                .get("acme.sample.tools")
                .unwrap()
                .manifest
                .version
                .to_string(),
            "1.1.0"
        );

        // 5. Disable both a built-in and the user plugin and verify fresh reload restores them identically.
        wb.set_plugin_enabled("glcode.tool.gitlab", false).unwrap();
        wb.set_plugin_enabled("acme.sample.tools", false).unwrap();
        let mut reloaded = PluginHost::with_builtins().unwrap();
        assert!(reloaded.load_installed_dir(&plugins_dir).is_empty());
        reloaded.apply_disabled_plugins(&wb.settings.disabled_plugins);
        assert_eq!(reloaded.len(), 10);
        assert_eq!(
            reloaded.get("glcode.tool.gitlab").unwrap().state,
            PluginState::Disabled
        );
        assert_eq!(
            reloaded.get("acme.sample.tools").unwrap().state,
            PluginState::Disabled
        );

        // 6. Uninstall removes user plugin from memory and disk and cleans disabled_plugins.
        wb.uninstall_plugin("acme.sample.tools").unwrap();
        assert_eq!(wb.plugin_counts(), (8, 9));
        assert!(wb.plugin_host.get("acme.sample.tools").is_none());
        assert_eq!(
            wb.settings.disabled_plugins,
            vec!["glcode.tool.gitlab".to_string()]
        );

        // 7. Search Everywhere finds the Plugins screen action.
        let search_resp = wb.index.search_everywhere(
            "Plugins",
            glcode_index::search::SearchScope::Actions,
            glcode_index::search::IndexState::Smart,
            20,
        );
        assert!(
            search_resp
                .hits
                .iter()
                .any(|h| h.action_id.as_deref() == Some("glcode.openPlugins")),
            "expected glcode.openPlugins in action search hits: {:?}",
            search_resp.hits
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn markdown_builtin_plugin_modes_tasks_formatting_and_toggle() {
        use glcode_editor::{MarkdownViewMode, MdFormatAction};
        use glcode_plugin_host::MARKDOWN_PLUGIN_ID;

        let base = std::env::temp_dir().join(format!(
            "glcode-md-studio-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("main.go"), "package main\nfunc main() {}\n").unwrap();
        std::fs::write(
            base.join("README.md"),
            "# Welcome\n\n- [ ] Build WYSIWYG\n- [x] Ship plugins\n\nHello world\n",
        )
        .unwrap();

        let state_db = glcode_core::state::WorkspaceStateDb::open_in_memory().unwrap();
        let mut wb = WorkbenchState::open_workspace_with_state_db(&base, state_db).unwrap();

        // 1. Built-in Markdown plugin is enabled; studio only activates on Markdown tabs.
        assert!(wb.is_markdown_plugin_enabled());
        wb.open_file("main.go", Some(1)).unwrap();
        assert!(!wb.active_markdown_studio_enabled());

        wb.open_file("README.md", Some(1)).unwrap();
        assert!(wb.active_markdown_studio_enabled());
        assert_eq!(wb.markdown_view_mode, MarkdownViewMode::LiveSplit);

        // 2. Switching across all 4 modes persists into settings.markdown_view_mode.
        for (mode, expected_str) in [
            (MarkdownViewMode::Wysiwyg, "wysiwyg"),
            (MarkdownViewMode::Preview, "preview"),
            (MarkdownViewMode::Source, "source"),
            (MarkdownViewMode::LiveSplit, "live"),
        ] {
            wb.set_markdown_view_mode(mode);
            assert_eq!(wb.markdown_view_mode, mode);
            assert_eq!(wb.settings.markdown_view_mode, expected_str);
        }

        // 3. Disabling the built-in Markdown plugin cleanly disables Markdown Studio; re-enabling restores it.
        wb.set_plugin_enabled(MARKDOWN_PLUGIN_ID, false).unwrap();
        assert!(!wb.is_markdown_plugin_enabled());
        assert!(!wb.active_markdown_studio_enabled());
        wb.set_plugin_enabled(MARKDOWN_PLUGIN_ID, true).unwrap();
        assert!(wb.active_markdown_studio_enabled());

        // 4. Interactive task checkbox toggle + Undo support.
        assert!(wb.toggle_active_markdown_task(2));
        let text_after = wb.active_tab().unwrap().doc.buffer.to_string();
        assert!(text_after.contains("- [x] Build WYSIWYG"));
        assert!(wb.active_tab().unwrap().doc.dirty);
        assert!(wb.active_tab_mut().unwrap().doc.undo().unwrap());
        assert!(wb
            .active_tab()
            .unwrap()
            .doc
            .buffer
            .to_string()
            .contains("- [ ] Build WYSIWYG"));

        // 5. Formatting action updates Markdown cleanly via transactional edit.
        let cur_text = wb.active_tab().unwrap().doc.buffer.to_string();
        let hello_pos = cur_text.find("Hello").unwrap();
        wb.active_tab_mut().unwrap().doc.cursors =
            glcode_editor::CursorSet::from_selections(vec![glcode_editor::Selection::new(
                hello_pos,
                hello_pos + 5,
            )]);
        assert!(wb.apply_active_markdown_format(MdFormatAction::Bold));
        assert!(wb
            .active_tab()
            .unwrap()
            .doc
            .buffer
            .to_string()
            .contains("**Hello** world"));

        // 6. Search Everywhere exposes all 4 Markdown mode commands.
        let resp = wb.index.search_everywhere(
            "Markdown",
            glcode_index::search::SearchScope::Actions,
            glcode_index::search::IndexState::Smart,
            20,
        );
        for action_id in [
            "glcode.markdown.modeWysiwyg",
            "glcode.markdown.modeLive",
            "glcode.markdown.modePreview",
            "glcode.markdown.modeSource",
        ] {
            assert!(
                resp.hits
                    .iter()
                    .any(|h| h.action_id.as_deref() == Some(action_id)),
                "missing action {action_id} in search hits"
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
