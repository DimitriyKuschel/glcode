# GLCode Architecture

This document describes GLCode's process architecture, Cargo workspace boundaries, core invariants, and extension points.

---

## 1. Design Principles & Non-Negotiable Invariants

1. **Clean-room engineering:** Zero branding, icons, themes, or proprietary source code copied from JetBrains or any other IDE vendor. All compatibility is strictly functional.
2. **Strict UI ↔ Backend separation:** None of the 14 backend crates (`glcode-common`, `glcode-core`, `glcode-editor`, `glcode-index`, `glcode-lsp`, `glcode-dap`, `glcode-vcs`, `glcode-terminal`, `glcode-db`, `glcode-docker`, `glcode-k8s`, `glcode-plugin-api`, `glcode-plugin-host`, `glcode-remote`) may depend on any GUI toolkit (`gtk`, `gdk`, `cairo`, `pango`, `gpui`, etc.). All backend APIs return plain serializable Rust data structures.
3. **Resilient indexing:**
   - Files larger than `max_file_bytes` (default `10 MiB`) are skipped without reading their contents into RAM.
   - Unreadable directories (e.g., `chmod 000`) are skipped silently with a single warning entry in `IndexReport::warnings`, never panicking or blocking the UI.
   - `.gitignore` rules, standard build artifact directories, and `compose.yaml` bind-mount volume paths are excluded automatically.
4. **Hard performance budgets:** Enforced automatically by `glcode bench --files 300 --check-budgets` in CI:
   - Cold headless workbench startup `< 1 s` (hard limit `2 s`)
   - Open 10,000-line file + syntax highlight `< 50 ms` (hard limit `150 ms`)
   - Keystroke edit latency p99 `< 16 ms` (hard limit `33 ms`)
   - Search Everywhere p95 `< 50 ms` (hard limit `150 ms`)
   - Find in Files `< 100 ms` (hard limit `1 s`)
   - Open 100 MiB file in `O(1)` memory lazy viewer `< 250 ms`
   - Warm workbench startup from the index cache `< 150 ms` (hard limit `400 ms`)
   - Instant project open from the index cache `< 50 ms` (hard limit `200 ms`)
   - GUI process start → first painted frame `< 600 ms` (hard limit `1 s`; needs a display, so it is skipped in CI)
   - Nothing on the path to the first frame may walk the project tree, run `git`, read many files, or rasterise icons synchronously; the GUI opens from the index cache and verifies it in the background.
5. **Security by default:**
   - Untrusted workspaces open in **Restricted Mode**: project settings and saved data sources are not loaded, and language servers, run configurations, `docker compose up`, AI agents, and integrations do not run until the user trusts the project.
   - Secret-looking values are masked in run, terminal, and agent output and in text sent to AI CLIs.
   - Native `.so`/`.dll` plugins are not supported; plugin capabilities must be approved by the user. (The WASM runtime and external-process plugin launching are not implemented yet; see section 5.)

---

## 2. Four-Layer Process Architecture

```
+-------------------------------------------------------------------+
| Layer 1: UI Shell (glcode-ui)                                     |
|  - Backend-agnostic WorkbenchState, 3-edge docking, tabs,         |
|    Search Everywhere modal, keymaps, headless snapshot renderer   |
|  - Pluggable native renderer (`gui` feature: GTK3/Cairo/Pango;    |
|    architectural seam prepared for GPUI — see ADR-0001)           |
+-------------------------------------------------------------------+
                 | Local in-process call (today)  OR  Binary RPC (bincode)
                 | via glcode-remote (protocol and `glcode host` only so far)
                 v
+-------------------------------------------------------------------+
| Layer 2: Workspace Host & Core Services                           |
|  - glcode-core     (settings, themes, keymaps, l10n, trust, MCP)  |
|  - glcode-editor   (Rope, multi-cursor, WAL, highlighter, MD)     |
|  - glcode-index    (3-layer indexer, trigrams, Search Everywhere) |
|  - glcode-vcs      (Git diff, blame, hunk staging, 3-way merge)   |
|  - glcode-terminal (Unix PTY, VT100/ANSI/TrueColor, OSC 133)      |
|  - glcode-db       (SQLite/PG/MySQL/Redis, ER, table editor)      |
|  - glcode-docker   (Engine socket API, Compose parser)            |
|  - glcode-k8s      (kubeconfig, resources, Helm, Kustomize)       |
+-------------------------------------------------------------------+
                 | JSON-RPC 2.0 / WIT / stdio / TCP
                 v
+-------------------------------------------------------------------+
| Layer 3: Language & Debug Protocol Clients                        |
|  - glcode-lsp (multi-server LSP 3.17+, test runners, coverage)    |
|  - glcode-dap (DAP client; not started from the GUI yet)          |
+-------------------------------------------------------------------+
                 | Capability-checked host boundary
                 v
+-------------------------------------------------------------------+
| Layer 4: 3-Tier Plugin Subsystem                                  |
|  - glcode-plugin-api  (WIT contract, plugin.toml, UI-DSL, SemVer) |
|  - glcode-plugin-host (Tier 1 Declarative, Tier 2 WASM Sandbox,   |
|                        Tier 3 External JSON-RPC Process)          |
+-------------------------------------------------------------------+
```

---

## 3. Three-Layer Workspace Index (`glcode-index`)

Inspired by public IntelliJ Platform indexing concepts (see [docs/INDEXER_DESIGN.md](INDEXER_DESIGN.md)), GLCode separates fast structural indexing from deep compiler-grade semantics provided by LSP servers:

1. **Layer 1 — Symbols (`symbols.rs`):** Fast lexical stub extractors for Go, Rust, TypeScript/JavaScript, Python, PHP, and Java that skip function bodies where appropriate while extracting types, methods, functions, and Go table-driven `t.Run` subtests.
2. **Layer 2 — Trigram Inverted Index (`trigram.rs`):** Case-insensitive 3-byte trigram index mapping trigrams to candidate file IDs. `Find in Files` intersects posting lists from shortest to longest, so only candidate files are read (95% of files pruned in the 1,000-file benchmark for a distinctive query).
3. **Layer 3 — Project Metadata, Run Markers & Endpoints (`metadata.rs`, `frameworks.rs`):** Extracts module/manifest metadata, gutter Run Line Markers (`main`, tests, benchmarks, subtests), framework routes for the unified **Endpoints** panel, and framework-specific static inspections.

All three layers serialize atomically to `.glcode/index.bin` with per-file content hashes for instant warm reloads and single-file incremental refreshes. The cache header carries a fingerprint of the extractor code, so a cache written by another GLCode version is re-parsed instead of trusted. The desktop app opens a project from this cache before the first frame and verifies it against the disk (plus Git status and TODOs) in the background; an inotify-based watcher then applies incremental changes. A Dumb Mode search state exists in the library but the GUI does not use it yet.

---

## 4. UI Backend Seam

`glcode-ui` is split into two layers (documented in [ADR-0001](ADR/0001-architecture-and-ui-backend.md)):

- **Headless Workbench Engine (`workbench.rs`, `layout.rs`, `tabs.rs`, `icons.rs`, `headless.rs`):** Compiles with `--no-default-features` and zero system GUI libraries. Drives deterministic ASCII/SVG layout snapshot tests and keyboard-navigation tests in CI without X11 or Wayland.
- **Native Desktop Renderer (`gui/` behind `--features gui`):** Renders the desktop IDE using GTK3 + Cairo + Pango + HarfBuzz, including a custom virtualized Cairo code editor canvas (syntax highlighting, gutter run markers, git change stripes, minimap, multi-cursor carets, inline blame, and Markdown preview).

---

## 5. Plugin Architecture

Plugins are strictly isolated into three progressive tiers (documented in [ADR-0002](ADR/0002-plugin-wit-and-sandbox.md), [Plugin Development Guide](PLUGIN_DEVELOPMENT.md), and [Plugin SDK Reference](PLUGIN_SDK.md)):

1. **Tier 1 — Declarative (`plugin.toml`):** Zero executable code. Contributes themes, snippets, keymaps, JSON schemas, project templates, grammar declarations, LSP/DAP server registrations, framework metadata, commands, and panel slots.
2. **Tier 2 — WebAssembly Component Model (`wit/glcode-plugin.wit`):** Validated via `wasmparser` and gated by explicit manifest capabilities (`fs_read`, `fs_write`, `network`, `exec`, `secrets`). **Status:** modules are validated and installed, but there is no WASM runtime yet, so Tier 2 plugins do not execute.
3. **Tier 3 — External Process (JSON-RPC 2.0 over stdio):** Child processes for heavy analyzers, framework tools, or custom language backends, requiring an `Exec` capability for the exact binary name, approved by the user. **Status:** the host-side process wrapper exists, but the desktop app does not launch external-process plugins yet.

---

## 6. Architecture Decision Records

- [ADR-0001: 4-Layer Process Architecture & UI Backend Seam](ADR/0001-architecture-and-ui-backend.md)
- [ADR-0002: 3-Tier Plugin Architecture, WIT Contract & Capability Sandbox](ADR/0002-plugin-wit-and-sandbox.md)
