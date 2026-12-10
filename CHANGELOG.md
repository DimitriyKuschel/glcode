# Changelog

All notable changes to **GLCode** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Native Windows build (`x86_64-pc-windows-gnu`, GTK3 from MSYS2): a ConPTY backend for the embedded terminal (with PowerShell / `cmd` shell profiles), SQLite bundled into the binary, and process memory reporting through `GetProcessMemoryInfo`.
- Public repository documentation: `README.md` (with an explicit list of features that are library-only), `CONTRIBUTING.md`, `MAINTAINERS.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`, dual `LICENSE-APACHE` / `LICENSE-MIT`, `docs/PLATFORM_SUPPORT.md`, `docs/PLUGIN_DEVELOPMENT.md`, `docs/PLUGIN_SDK.md`, GitHub issue forms, pull request template, and CI / release workflows.
- `glcode-common` crate with shared helpers (atomic and owner-only file writes, per-user paths, shell quoting, `PATH` lookup, `.env` parsing, process groups, startup timeline, Unicode cell widths), replacing diverging copies in several crates.
- Instant project open: the desktop app opens a project from `.glcode/index.bin` and verifies files, Git status, and TODOs in the background after the first frame. `GLCODE_TRACE_STARTUP=1` prints every startup stage.
- Benchmark budgets for the GUI first frame (`< 1 s`) and instant open (`< 200 ms`); the benchmark runs in an isolated profile.
- Terminal support for wide (CJK, emoji) and combining characters.
- `glcode plugins <dir>` validates plugins of all three tiers.

### Changed
- Startup from process launch to the first painted frame went from about 1.0 s to about 0.45 s on the reference project; the splash screen only appears for loads longer than 400 ms, and icon rasters are cached on disk.
- Network database operations (queries, schema introspection, EXPLAIN, Test Connection, table edits), Git fetch/pull/push/clone, file paste and drag-and-drop, and Git worktree creation run off the UI thread.
- The file watcher uses inotify events instead of polling and ignores read-only events.
- The index cache records a fingerprint of the extractor code; caches written by another version are re-parsed in the background instead of being trusted. Each process writes its own temporary cache file.
- The LSP client reads server messages on a background thread, times out requests with `$/cancelRequest`, and restarts crashed servers (up to 3 times).
- Undo history is bounded (5,000 steps or 64 MiB).

### Fixed
- macOS: trackpad and Magic Mouse scrolling jumped dozens to hundreds of lines in the editor, terminal, Git graph, ER diagram and tab strips. GTK's Quartz backend reports smooth-scroll deltas in pixels; they are now converted to wheel notches using each widget's row height (X11 and Wayland behave as before).
- macOS: the memory indicator showed `0.0 MB` for every value. Process memory is now read from Mach `task_info`, and platforms without a source show `—` instead of zeros.
- macOS: the documented Homebrew dependencies were missing `librsvg` and `adwaita-icon-theme`, so the GUI drew no icons. The docs list them, GLCode warns once on stderr when the SVG loader is missing, and `glcode doctor` checks for it.
- Terminal: output containing a CSI sequence with an oversized parameter (for example `ESC[5G ESC[18446744073709551615X`) overflowed the cursor arithmetic and crashed the whole IDE. CSI parameters are now clamped to 65,535 ([#3](https://github.com/DimitriyKuschel/glcode/pull/3), thanks to @faustojc).
- Invert Boolean on a field access, method call or index expression put the `!` inside the expression (`cfg.!enabled`), which does not compile. It now negates the whole operand (`!cfg.enabled`, `!items[i].Valid()`, `!$this->enabled`, Python `not self.enabled`) with its member chain, calls, indexes and tighter prefixes (`await`, `new`, casts, `*p`), removes an existing negation (also `!(x.ok)`), adds parentheses where Python's `not` would otherwise negate a comparison, offers nothing when it cannot delimit the operand (for example a regex literal receiver), and is no longer offered for words in strings and comments ([#19](https://github.com/DimitriyKuschel/glcode/issues/19)).
- Language servers were never told about files changed outside the editor (an AI agent in the terminal, `git pull`, another editor), so Problems kept showing errors that were already fixed until the servers were restarted. GLCode now announces `workspace/didChangeWatchedFiles` (dynamic registration and relative patterns), keeps the file watchers each server registers, and sends it every change the workspace watcher sees, including after Reload All from Disk and Project view file operations; a server that registered no watchers gets the changes of its own languages, and rust-analyzer keeps its own watcher. A tab dropped because its file was deleted (on disk or from the Project view) now also closes the document in the language server, which kept the deleted file's old text before ([#4](https://github.com/DimitriyKuschel/glcode/issues/4)).
- **Security:** GitLab tokens could be sent to a host named by a repository's `.glcode/integrations.toml`; MCP `read_file` could read files outside the workspace; Restricted Mode did not cover project settings, data sources, language servers, Compose, AI agents, and integrations; project settings could weaken user-level limits and leaked into the global config; secrets were written world-readable before `chmod`; vault keys were predictable across workspaces; shell quoting used double quotes; `glcode host` accepted paths outside the workspace; plugin `Exec` capabilities approved themselves and signatures were not verified; ZIP bombs were measured by declared sizes; read-only database connections could be bypassed; Git could block on credential prompts; secret masking missed common formats.
- **Crashes and data loss:** `RefCell` double borrows in the table editor, export and run configurations; typing within one second after save did not mark the file dirty; closing the window did not ask about unsaved changes; non-UTF-8 files were corrupted on save; saves were not atomic; Replace All could write to the wrong file; case-only renames could overwrite another file; panics in the Go tokenizer, SQL splitter, Markdown and highlighting on non-ASCII text; terminal escape sequences could hang the UI; LSP failed in non-ASCII paths; compose bind mounts excluded every directory with the same name; regex Find in Files dropped matches.
- **Build & runtime:** `--no-default-features` builds still linked GTK because the workspace dependency on `glcode-ui` kept its default `gui` feature; stopping an external-process plugin hung forever when the plugin had started child processes (plugins now run in their own process group); `serde_json` updated to 1.0.157 (RUSTSEC-2026-0650).
- **Editor:** Delete with multiple cursors removed the wrong characters; edits in the split pane were not sent to the language server; the split pane's context menu acted on the primary pane's file; one-shot popovers and dialog closures leaked for the whole session.

## [0.1.0] - 2026-12-01

### Added
- Initial 15-crate Rust workspace with strict separation between the 13 UI-free backend crates and `glcode-ui`.
- Several of the subsystems below shipped as tested library code without desktop integration (debugging, crash recovery, WASM and external-process plugins, remote development, most Kubernetes features, and others); see "Library Code, Not Yet in the Desktop App" in `README.md`.
- **Editor (`glcode-editor`):** Rope buffer with UTF-16 LSP metrics, multi-cursors, transactional undo/redo tree, WAL crash recovery, incremental syntax highlighting, folding, postfix/live/Emmet templates, Markdown WYSIWYG/Live Split/Preview studio, and large-file & hex viewer.
- **Indexer (`glcode-index`):** 3-layer incremental indexer (symbols, trigrams, project metadata/run markers/endpoints), binary cache `.glcode/index.bin`, Search Everywhere (CamelHump + Dumb Mode), Find/Replace in Files, and debounced file watcher.
- **LSP & DAP (`glcode-lsp`, `glcode-dap`):** Multi-server LSP 3.17+ client, structured test runners + LCOV/Cobertura coverage, unified DAP client with Docker path mapping.
- **VCS, Terminal, DB & DevOps (`glcode-vcs`, `glcode-terminal`, `glcode-db`, `glcode-docker`, `glcode-k8s`):** Git gutter diff, inline blame, partial staging, 3-way merge, commit graph, worktrees; Unix PTY terminal with VT100/ANSI/TrueColor & OSC 133; SQLite/PG/MySQL/Redis database console, ER diagram, and table editor; Docker/Compose & Kubernetes/Helm/Kustomize managers.
- **Core (`glcode-core`):** Project/SDK detection, Restricted Mode, layered TOML settings & sync, 8 clean-room themes + VS Code theme import, 4 keymaps, 5 Fluent locales (`en`, `ru`, `de`, `fr`, `uk`), `.http` client, Flamegraph profiler, SARIF linters, GitLab MR/CI, AI CLI harnesses + MCP server, and `.idea` importer.
- **Plugins (`glcode-plugin-api`, `glcode-plugin-host`):** 3-tier plugin system (Declarative, WASM WIT capability sandbox, External JSON-RPC 2.0 process), local archive installer, Plugins Manager UI, and 9 built-in plugins.
- **Remote & UI (`glcode-remote`, `glcode-ui`, `glcode-cli`):** Versioned `bincode` RPC protocol, SSH/Dev Container/WSL2 bridges, headless snapshot renderer, native GTK3/Cairo/Pango desktop GUI, and CI performance budget benchmark suite.
