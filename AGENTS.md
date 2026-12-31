# GLCode — AGENTS.md

Purpose: **GLCode** is a clean-room, full-featured polyglot desktop IDE written in Rust that consolidates JetBrains-style workflows (GoLand, PhpStorm, WebStorm, PyCharm, RustRover, DataGrip, IntelliJ IDEA Ultimate) into a single native application (see [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)).

## Cargo Workspace Structure (16 Crates)

- `crates/common` (`glcode-common`) — Small shared helpers used instead of per-crate copies: crash-safe `atomic_write` / owner-only `write_private`, per-user config/data paths (`GLCODE_CONFIG_DIR` / `GLCODE_DATA_DIR` overrides), POSIX `shell_quote` and executable lookup, `.env` parsing, process-group termination, JS regex literal scanning. Depends only on `dirs` and `libc`.
- `crates/core` (`glcode-core`) — Workspace core: project/monorepo/script/SDK detection, Restricted Mode / project trust and SQLite state, layered settings (`settings.toml` + Settings Sync), 8 original TOML themes + VS Code theme import, keymaps (`jetbrains`/`vscode`/`vim`/`emacs` + Double-Shift), Fluent localization (`en`/`ru`/`de`/`fr`/`uk`), run configurations (`.glcode/run/*.toml` + `.env`), secret masking & process supervisor, SARIF linters, HTTP client (`.http`), built-in static web server for Open In → Browser (`web_server`), Flamegraph profiler + diff, GitLab MR/CI + suggestion apply, AI CLI harnesses (Claude Code, Codex CLI, Antigravity CLI, OpenCode) with headless JSON-stream runs (`agent_run`) + MCP server, `.idea` importer.
- `crates/editor` (`glcode-editor`) — Rope buffer (line & UTF-16 LSP metrics), multi-cursors & rectangular selection, transactional undo/redo tree, crash-recovery WAL & 30-day local history, incremental syntax highlighting + semantic tokens, folding/structure/breadcrumbs/sticky scroll, postfix templates (Go, Rust, TS/JS, Python, PHP), Live Templates, Surround With, Emmet, language injections, Markdown WYSIWYG/Live Split/Preview studio, lazy viewer for large files (>10 MiB / 1 GiB) and hex viewer.
- `crates/index` (`glcode-index`) — 3-layer incremental indexer (multi-language symbols, trigrams, project metadata + run markers + unified Endpoints panel for CodeIgniter 3/4, Swoole, Laravel/Symfony, Next/Nuxt/NestJS/SvelteKit, FastAPI/Django, Spring Boot, Go), binary cache `.glcode/index.bin`, Search Everywhere (CamelHump + Dumb Mode), Find/Replace in Files (regex + glob + preview), debounced watcher.
- `crates/lsp` (`glcode-lsp`) — Multi-server LSP 3.17+ client (`gopls`, `rust-analyzer`, `typescript-language-server`, `basedpyright`+`ruff`, `phpactor`/`intelephense`, HTML/CSS/Tailwind, `jdtls`, `yaml-language-server`, `taplo`), test runners (`go test -json`, `cargo test`, `pytest`), and LCOV/Cobertura coverage parsers.
- `crates/dap` (`glcode-dap`) — Unified DAP client over stdio/TCP (`Delve`, `CodeLLDB`, `debugpy`, `js-debug`, `Xdebug 3` + Docker path mapping, `java-debug`), conditional/log breakpoints, inline variable values.
- `crates/vcs` (`glcode-vcs`) — Git integration (fast read + system `git` CLI for mutations): Myers gutter diff, inline blame, hunk/line partial staging, changelists, 3-way auto-merge conflict resolver, semantic commit graph, interactive rebase, git worktrees.
- `crates/terminal` (`glcode-terminal`) — Embedded Unix PTY terminal (`nix`), VT100/ANSI/TrueColor screen buffer, scrollback with search, OSC 133 shell integration, clickable `file:line` links, shell/Docker/K8s/SSH profiles.
- `crates/db` (`glcode-db`) — Database engine (live SQLite via `rusqlite` + PostgreSQL/MySQL/Redis adapters), schema tree, ER diagram, schema diff, SQL console with schema-aware completion, transactional table editor with SQL preview and CSV/JSON/SQL export, auto-discovery from `compose.yaml`/`.env`.
- `crates/docker` (`glcode-docker`) — Docker/Podman/Colima/OrbStack client (Unix socket HTTP API + CLI), `compose.yaml` parser with automatic bind-mount volume exclusion from the indexer and gutter markers.
- `crates/k8s` (`glcode-k8s`) — `kubeconfig` parser, Kubernetes resource tree, logs/exec/port-forward/scale/diff/apply, Helm and Kustomize.
- `crates/plugin-api` (`glcode-plugin-api`) — Versioned plugin contract: WIT (`wit/glcode-plugin.wit`), `plugin.toml` manifest, capability permissions, declarative UI-DSL, SemVer N-2 compatibility, SHA-256 registry schema.
- `crates/plugin-host` (`glcode-plugin-host`) — 3-tier plugin host: declarative loader, WASM validator (`wasmparser`) + capability sandbox, external JSON-RPC 2.0 processes, local archive installer, and 9 built-in plugins.
- `crates/remote` (`glcode-remote`) — Versioned binary RPC protocol `UI ↔ core` (`bincode`), SSH backend, `.devcontainer/devcontainer.json` (JSONC) parser, and WSL2 bridge.
- `crates/ui` (`glcode-ui`) — Backend-agnostic workbench model, 3-edge docking, clean-room SVG icons, headless snapshot renderer for CI tests, and native desktop GUI (`gui` feature: GTK3 + Cairo + Pango with custom Cairo editor canvas, Double-Shift Search Everywhere, and all dock panels; GPUI seam documented in `docs/ADR/0001-architecture-and-ui-backend.md`).
- `crates/app` (`glcode-cli` / binary `glcode`) — Single entrypoint launching desktop GUI, remote RPC host, MCP server, CLI utilities, and CI benchmarks.

## Mandatory Invariants

1. **Clean-room implementation:** Never copy JetBrains branding, icons, themes, or proprietary source code. Maintain functional compatibility only.
2. **Indexer resilience:**
   - Files exceeding `max_file_bytes` (default `10 MiB`) are skipped without reading into RAM.
   - Unreadable directories are skipped silently with one entry in `IndexReport::warnings`, never panicking or failing UI loads.
   - `.gitignore`, standard build artifact folders, and `compose.yaml` bind-mount volumes are respected.
   - `.glcode/index.bin` stores extracted symbols for files that are not re-parsed while unchanged.
     Its header carries a fingerprint of the extractor sources (`crates/index/build.rs`,
     `ANALYZER_SOURCES`): a new source file whose output lands in the cache must be added there,
     or caches keep serving symbols from the old extractor.
3. **UI / Backend separation:** None of the 14 backend crates may depend on any GUI toolkit; all return serializable data.
4. **Performance budgets:**
   - Cold startup `< 1 s` (hard limit `2 s`)
   - Open 10,000-line file with highlighting `< 50 ms` (hard limit `150 ms`)
   - Search Everywhere p95 `< 50 ms` (hard limit `150 ms`)
   - Find in Files `< 100 ms` (hard limit `1 s`)
   - Open 100 MiB file without stalling or reading fully into RAM (`< 250 ms`)
   - GUI process start → first painted frame `< 600 ms` (hard limit `1 s`) and instant open from the
     index cache `< 50 ms` (hard limit `200 ms`); both are checked by `glcode bench --check-budgets`
     (via `glcode gui --startup-probe`). `GLCODE_TRACE_STARTUP=1` prints every startup stage.
   - Nothing on the path to the first frame may walk the project tree, run `git`, read many files or
     rasterise icons synchronously: the GUI opens with `open_workspace_deferred_with_progress` and
     verifies the index/Git after the first frame (`App::start_deferred_verification`). The file
     watcher must ignore read-only events (`IN_OPEN`), or it rescans the tree in a loop.
5. **Localization parity:** Keep all 5 Fluent locale bundles (`crates/core/locales/{en,ru,de,fr,uk}.ftl`) in key and placeholder parity.

## Feature Status (what the GUI actually uses)

Several capabilities listed above exist as tested library code but are **not wired into the
desktop GUI yet**. Do not describe them as shipped features:

- **Debugging (DAP):** no debug session is started from the UI; breakpoints are stored only.
  The built-in Xdebug/Java adapter definitions do not speak DAP as configured.
- **Crash-recovery WAL / 30-day Local History** (`editor::recovery`): not called by the GUI.
- **Plugins:** manifests are validated, installed (with capability consent) and enabled/disabled;
  there is no WASM runtime and external-process plugins are not spawned by the GUI. Plugin
  contributions (themes, snippets, keymaps, LSP/DAP registrations, commands) are only listed in
  the Plugins dialog; nothing applies them (only the built-in Markdown plugin's toggle has effect).
  Registry packages count as verified only after `RegistryPluginEntry::verify_signature`.
- **Remote (SSH / Dev Containers / WSL2):** only the binary RPC protocol and `glcode host` exist.
- **Kubernetes:** the UI shows the current context/namespace only.
- **SARIF linters, Flamegraph profiler, Settings Sync, VS Code theme import, `.http` execution,
  coverage parsers, changelists, 3-way auto-merge, semantic tokens, language injections:**
  library code without UI integration.
- **Keymaps:** chord bindings (`Ctrl+X Ctrl+S`) are not dispatched; the Vim preset has no modal
  editing.
- **Large files:** files above the threshold open as a read-only preview of their first 2 MiB.

Restricted Mode: until a project is trusted, its `.glcode/settings.toml` and saved data sources
are not loaded and language servers, run configurations, `docker compose up`, AI agents/review,
integrations and the built-in web server do not run.

## Build & Verification Commands

```bash
cargo test --workspace
cargo test --workspace --no-default-features
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
cargo build --release
./target/release/glcode bench --files 300 --check-budgets
./target/release/glcode gui fixtures/sample-go-app
```
