# GLCode IDE

[![License: Apache-2.0 OR MIT](https://img.shields.io/badge/license-Apache--2.0%20OR%20MIT-blue.svg)](#license)
[![Rust](https://img.shields.io/badge/rust-2021%20edition%20(stable)-orange.svg)](rust-toolchain.toml)
[![CI](https://github.com/DimitriyKuschel/glcode/actions/workflows/ci.yml/badge.svg)](https://github.com/DimitriyKuschel/glcode/actions/workflows/ci.yml)

**GLCode** is a fast, clean-room, polyglot desktop IDE written in Rust. It brings JetBrains-style workflows (Search Everywhere, gutter run markers, refactorings, Git and database tools) to a single native application that opens a project in well under a second.

GLCode is developed by Greenline Software LLC and released under `Apache-2.0 OR MIT`.

> **Project status: early development (`0.1.x`).** The desktop app is usable for day-to-day editing, navigation, Git and database work. Several subsystems exist as tested library code but are **not wired into the desktop app yet**; they are listed separately below so you know exactly what to expect.

> **Clean-room commitment:** GLCode is an independent implementation. It contains no branding, icons, themes, or proprietary code from JetBrains or any other vendor. Compatibility is functional only (workflows, keymaps, and `.idea` project import).

---

## What Works in the Desktop App

- **Editor** — Rope text buffer with UTF-16 LSP metrics, multiple cursors, undo/redo, incremental syntax highlighting, folding, breadcrumbs, postfix templates (Go, Rust, TS/JS, Python, PHP), Live Templates, Surround With, Emmet, Markdown WYSIWYG / Live Split / Preview, input methods (dead keys, Compose, CJK), and CRLF line endings and legacy encodings preserved on save. Files above 10 MiB open as a read-only preview of their first 2 MiB.
- **Index & search** — Parallel 3-layer indexer (symbols, trigrams, project metadata) with a binary cache (`.glcode/index.bin`) that lets a project open instantly and verifies it in the background, CamelHump Search Everywhere (`Double Shift`), regex/glob Find & Replace in Files with preview, gutter Run Line Markers (including Go table-driven `t.Run` subtests), and Endpoints and TODO tool windows.
- **Language servers** — Multi-server LSP 3.17 client (`gopls`, `rust-analyzer`, `typescript-language-server`, `basedpyright` + `ruff`, `phpactor` / `intelephense`, HTML/CSS/Tailwind, `jdtls`, `yaml-language-server`, `taplo`): diagnostics, completion, hover, go to definition, rename, formatting, code actions, and inlay hints, with request timeouts and automatic restart of servers that crash or stop responding. Servers are told about files changed outside the editor (`workspace/didChangeWatchedFiles`). Go tests run from the gutter via `go test -json`.
- **Git** — Gutter diff, inline blame, hunk staging, commit, branches, background fetch/pull/push, commit graph, interactive rebase, and worktrees.
- **Terminal** — Embedded Unix PTY with a VT100/ANSI/TrueColor screen buffer, scrollback, and correct widths for CJK, emoji, and combining characters.
- **Databases** — Live SQLite (`rusqlite`) plus PostgreSQL, MySQL/MariaDB, and Redis through their command-line clients (`psql`, `mysql`, `redis-cli`), run off the UI thread (each console run is its own client session, so a transaction has to be run as a whole; `BEGIN`, `COMMIT`, `ROLLBACK`, or Redis `MULTI`, `EXEC` and `WATCH` run on its own is refused; a Redis console runs one command per line): schema tree, ER diagram, SQL console with schema-aware completion, transactional table editor with SQL preview, CSV/JSON/SQL export, and auto-discovery from `compose.yaml` / `.env`.
- **Docker, integrations & AI agents** — Compose services panel (bind-mount volumes are excluded from indexing), GitLab merge requests and CI pipelines, Asana tasks, local AI coding CLIs (Claude Code, Codex CLI, Antigravity CLI, OpenCode) in a chat or a terminal, optionally in isolated Git worktrees, and an agent team (lead, developers, reviewer) working through a live kanban board, and a built-in stdio MCP server (`glcode mcp <dir>`).
- **Workspace** — Restricted Mode for untrusted projects, layered settings (`settings.toml` per user and per project), a Settings dialog for the interface, editor and terminal fonts, line height, indentation, display options (whitespace, caret shape, right margin) and actions on save (`Ctrl+Alt+S`), font zoom with `Ctrl` + mouse wheel, **Open In → Browser** for HTML and SVG files over a built-in web server on `127.0.0.1` (trusted projects only; `[web_server]` in `settings.toml` sets the `port` and the `root` directory, such as `dist`), 8 original themes, `jetbrains` and `vscode` keymaps, 5 UI languages (`en`, `ru`, `de`, `fr`, `uk`), `.idea` run configuration and data source import, and a Plugins manager that installs, enables, and disables plugins.

### Library Code, Not Yet in the Desktop App

These subsystems are implemented and tested as libraries, but the desktop app does not use them yet:

- **Debugging (DAP):** a DAP client and adapter definitions exist; no debug session can be started from the UI (breakpoints are only stored).
- **Crash-recovery WAL and 30-day Local History** (`glcode-editor::recovery`).
- **Plugins:** manifests of all three tiers are validated and installed (with capability consent), but their contributions (themes, snippets, keymaps, language server and debugger registrations, commands) are only listed in the Plugins manager, not applied. There is no WASM runtime, and external-process plugins are not launched. Disabling the built-in Markdown plugin is the only plugin switch that changes the app today.
- **Remote development (SSH, Dev Containers, WSL2):** only the binary RPC protocol and `glcode host` exist.
- **Kubernetes:** the UI shows the current context and namespace only; the resource explorer, Helm, and Kustomize support are library code.
- **Also library-only:** SARIF linters, Flamegraph profiler, Settings Sync, VS Code theme import, `.http` request execution, LCOV/Cobertura coverage, changelists, 3-way auto-merge, semantic tokens, language injections, hex viewer, Dumb Mode, terminal scrollback search / clickable links / OSC 133, chord keybindings (`Ctrl+X Ctrl+S`), and Vim modal editing (the `vim` and `emacs` keymap presets only cover single-key shortcuts).

---

## Platform Support

See **[docs/PLATFORM_SUPPORT.md](docs/PLATFORM_SUPPORT.md)** for per-OS dependencies, build commands, and troubleshooting.

| Operating System | Desktop GUI (default build) | Headless / CLI (`--no-default-features`) | Notes |
| --- | --- | --- | --- |
| **Linux** (Wayland & X11) | Supported (primary) | Supported | Developed on `x86_64`; CI runs on `x86_64`. Requires GTK 3.24+ and SQLite development headers. |
| **macOS** (Apple Silicon & Intel) | Expected to work with Homebrew GTK3; not tested in CI | Supported (tested in CI) | Install `gtk+3`, `librsvg`, `adwaita-icon-theme`, `pkg-config`, `sqlite` via Homebrew. |
| **Windows 10 / 11 via WSL2 + WSLg** | Supported (recommended on Windows) | Supported | Build and run inside the Linux distribution. |
| **Windows (native)** | Not yet | Not yet | The `glcode` binary does not build natively: the terminal needs a ConPTY backend. 13 of the 16 crates compile on Windows. |

---

## Quick Start

### 1. Install Prerequisites

- **Rust toolchain** (stable; selected by [`rust-toolchain.toml`](rust-toolchain.toml))
- **Git 2.34 or newer** for the Git tools (Ubuntu 22.04 ships 2.34.1)
- **System libraries:**
  - **Ubuntu / Debian:**
    ```bash
    sudo apt-get update
    sudo apt-get install -y build-essential pkg-config libsqlite3-dev libgtk-3-dev
    ```
  - **Fedora / RHEL:**
    ```bash
    sudo dnf install -y gcc pkgconf-pkg-config sqlite-devel gtk3-devel
    ```
  - **Arch Linux:**
    ```bash
    sudo pacman -S --needed base-devel pkgconf sqlite gtk3
    ```
  - **macOS (Homebrew):**
    ```bash
    brew install pkg-config sqlite gtk+3 librsvg adwaita-icon-theme
    ```
    `librsvg` provides the SVG loader every GLCode icon needs, and `adwaita-icon-theme` the stock GTK icons used by dialogs. Homebrew's GTK3 pulls in neither; without them the UI shows no icons. `glcode doctor` checks for the SVG loader.
  - **Windows:** use **WSL2 (Ubuntu/Debian)** with the Linux commands above. On Windows 11, WSLg shows the GUI on your Windows desktop. See [Platform Support](docs/PLATFORM_SUPPORT.md#windows).

> Building headless only (CI, servers, CLI tools without GTK3)? Only `pkg-config` and the SQLite development headers are needed — build with `--no-default-features`.

### 2. Build & Run

```bash
git clone https://github.com/DimitriyKuschel/glcode.git
cd glcode

# Release build with the desktop GUI
cargo build --release

# Welcome screen (recent projects, folder picker)
./target/release/glcode

# Or open a project directly
./target/release/glcode gui fixtures/sample-go-app
```

### 3. Headless & CLI Mode

```bash
# Build without GTK3
cargo build --release --no-default-features

# Detected SDKs, language servers, debuggers and AI CLIs
./target/release/glcode doctor fixtures/sample-go-app

# Index a workspace, Search Everywhere, Find in Files
./target/release/glcode index fixtures/sample-go-app
./target/release/glcode search fixtures/sample-go-app TokenService
./target/release/glcode find fixtures/sample-go-app "NewTokenService"

# HTTP endpoints discovered across frameworks
./target/release/glcode endpoints fixtures/sample-ts-nest

# Import JetBrains .idea run configurations and data sources
./target/release/glcode import-idea /path/to/project

# Built-in and local plugins
./target/release/glcode plugins

# MCP server, or the binary RPC workspace host, over stdio
./target/release/glcode mcp /path/to/project
./target/release/glcode host --stdio /path/to/project

# Performance budget benchmark
./target/release/glcode bench --files 300 --check-budgets
```

Run `glcode --help` for the full command list.

---

## Performance Budgets

`glcode bench --files 300 --check-budgets` fails when a hard limit is exceeded; CI runs it on every pull request (headless build).

| Metric | Target | Hard limit | Reference (300 Go files / ~27k LOC, Linux, release build) |
| --- | --- | --- | --- |
| Cold headless workbench startup | `< 1,000 ms` | `< 2,000 ms` | `~8 ms` |
| Warm workbench startup (index cache) | `< 150 ms` | `< 400 ms` | `~5 ms` |
| Instant project open from the index cache (GUI path) | `< 50 ms` | `< 200 ms` | `~3 ms` |
| GUI process start → first painted frame | `< 600 ms` | `< 1,000 ms` | `~440 ms` |
| Open 10,000-line file with highlighting | `< 50 ms` | `< 150 ms` | `~10 ms` |
| Keystroke edit latency (p99) | `< 16 ms` | `< 33 ms` | `~0.03 ms` |
| Search Everywhere (p95) | `< 50 ms` | `< 150 ms` | `~3.5 ms` |
| Find in Files (trigram-pruned) | `< 100 ms` | `< 1,000 ms` | `~0.3 ms` |
| Open 100 MiB file (read-only lazy viewer) | — | `< 250 ms` | `~5 ms` |

The GUI first-frame metric needs a display and the `gui` feature, so it is measured on developer machines and skipped in CI. Set `GLCODE_TRACE_STARTUP=1` to print every startup stage.

---

## Workspace Architecture

GLCode is a 16-crate Cargo workspace. The 14 backend crates never depend on a GUI toolkit; only `glcode-ui` (behind its `gui` feature) and the `glcode` launcher do.

| Crate | Package | Responsibility |
| --- | --- | --- |
| [`crates/common`](crates/common) | `glcode-common` | Shared helpers: crash-safe atomic writes, per-user paths, shell quoting and `PATH` lookup, `.env` parsing, process groups, startup timeline, Unicode cell widths |
| [`crates/core`](crates/core) | `glcode-core` | Project/SDK detection, Restricted Mode & SQLite state, layered settings, themes, keymaps, Fluent localization, run configurations, GitLab, AI CLI harnesses & MCP server, `.idea` importer, built-in web server for browser previews |
| [`crates/editor`](crates/editor) | `glcode-editor` | Rope buffer, multiple cursors, undo/redo tree, highlighter, folding/structure, templates, Markdown studio, encodings, large-file viewer |
| [`crates/index`](crates/index) | `glcode-index` | 3-layer indexer, binary cache, Search Everywhere, Find/Replace in Files, file watcher, refactorings |
| [`crates/lsp`](crates/lsp) | `glcode-lsp` | Multi-server LSP 3.17 client, test runners (`go test -json`, `cargo test`, `pytest`), coverage parsers |
| [`crates/dap`](crates/dap) | `glcode-dap` | DAP client and adapter definitions (not used by the GUI yet) |
| [`crates/vcs`](crates/vcs) | `glcode-vcs` | Git integration: diff, blame, partial staging, commit graph, interactive rebase, worktrees |
| [`crates/terminal`](crates/terminal) | `glcode-terminal` | Unix PTY, VT100/ANSI/TrueColor screen buffer, scrollback, shell/Docker/K8s/SSH profiles |
| [`crates/db`](crates/db) | `glcode-db` | SQLite and CLI-based PostgreSQL/MySQL/Redis access, schema tree, ER diagram, SQL console, table editor, export, `compose.yaml` discovery |
| [`crates/docker`](crates/docker) | `glcode-docker` | Docker/Podman/Colima/OrbStack client, `compose.yaml` parser, volume exclusion |
| [`crates/k8s`](crates/k8s) | `glcode-k8s` | `kubeconfig` parser and Kubernetes/Helm/Kustomize command builders |
| [`crates/plugin-api`](crates/plugin-api) | `glcode-plugin-api` | Versioned plugin contract: WIT, `plugin.toml` manifest, capabilities, UI-DSL, SemVer rules, registry schema |
| [`crates/plugin-host`](crates/plugin-host) | `glcode-plugin-host` | Declarative loader, WASM validator, archive installer, built-in plugins |
| [`crates/remote`](crates/remote) | `glcode-remote` | Versioned `bincode` RPC protocol, SSH / Dev Containers / WSL2 helpers |
| [`crates/ui`](crates/ui) | `glcode-ui` | Workbench model, docking, icons, headless snapshot renderer, native GTK3/Cairo/Pango GUI (`gui` feature) |
| [`crates/app`](crates/app) | `glcode-cli` | The `glcode` binary: desktop launcher, RPC host, MCP server, CLI tools, benchmark |

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and the [Architecture Decision Records](docs/ADR/).

---

## Documentation

- [Platform Support](docs/PLATFORM_SUPPORT.md) — Linux, macOS, Windows (WSL2), optional language toolchains
- [Architecture Overview](docs/ARCHITECTURE.md) — process architecture, crate boundaries, invariants
- [Plugin Development Guide](docs/PLUGIN_DEVELOPMENT.md) and [Plugin SDK Reference](docs/PLUGIN_SDK.md)
- [Migrating from JetBrains IDEs](docs/JETBRAINS_MIGRATION_GUIDE.md) — shortcuts and `.idea` import
- [Indexer Design Notes](docs/INDEXER_DESIGN.md) — public IntelliJ Platform concepts and GLCode's hybrid indexer
- [Contributing](CONTRIBUTING.md), [Maintainers Guide](MAINTAINERS.md), [Security Policy](SECURITY.md), [Changelog](CHANGELOG.md)

---

## Development & Verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                        # with the GUI feature
cargo test --workspace --no-default-features  # headless, no GUI libraries
cargo deny check advisories licenses bans sources   # requires cargo-deny
```

---

## Trademarks

JetBrains, IntelliJ IDEA, GoLand, PhpStorm, WebStorm, PyCharm, RustRover, DataGrip, and RubyMine are trademarks of JetBrains s.r.o. Visual Studio Code is a trademark of Microsoft Corporation. GLCode is not affiliated with, endorsed by, or sponsored by these companies; their names are used only to describe compatibility.

---

## License

Copyright © 2026 Greenline Software LLC.

Dual-licensed under either of:

- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE) or <https://www.apache.org/licenses/LICENSE-2.0>)
- **MIT License** ([LICENSE-MIT](LICENSE-MIT) or <https://opensource.org/licenses/MIT>)

at your option. Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in GLCode shall be dual-licensed as above, without any additional terms or conditions.
