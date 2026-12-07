# ADR-0001: 4-Layer Process Architecture & UI Backend Seam

- **Status:** Accepted (partially implemented: the GTK3 renderer ships; there is no renderer trait yet, and the GTK code talks to `WorkbenchState` directly)
- **Date:** 2026-12-01
- **References:** [Architecture Overview](../ARCHITECTURE.md), [Platform Support](../PLATFORM_SUPPORT.md)

## Context

GLCode requires:
1. Strict separation between the **UI layer** (`glcode-ui`) and the **workspace host / backend** (`core`, `index`, `editor`, `lsp`, `dap`, `vcs`, `terminal`, `db`, `docker`, `k8s`, `plugin-host`, `remote`) so that local mode and SSH remote mode share a single versioned binary RPC protocol (`bincode` over local channel or SSH stdio/TCP/WebSocket).
2. Clean-room JetBrains-style ergonomics (3-edge docking tool windows, Double-Shift Search Everywhere, gutter Run/Debug line markers, multi-tab split editor, custom high-FPS canvas editor) with zero JetBrains branding, icons, themes, or proprietary code.
3. Cold startup < 1s, keystroke latency < 16ms, and deterministic headless UI snapshot testing in CI.
4. The preferred long-term UI toolkit is **GPUI** (with **Slint** as fallback), while local offline Linux build environments may not always have `gpui` / Vulkan SDK headers / `cmake` pre-installed.

## Decision

1. **`glcode-ui` is split into two cleanly separated strata:**
   - **Backend-agnostic Workbench & Scene Engine** (`workbench`, `layout`, `icons`, `headless`): owns all docking state, editor tab groups, Search Everywhere modal state, keyboard shortcut routing (including Double-Shift), theme application, and deterministic headless layout/SVG snapshot rendering (`--no-default-features` compiles with zero system GUI libraries for CI/headless servers).
   - **Pluggable Native Renderer** (a `UiBackend` boundary is planned; not yet extracted):
     - The default `gui` feature provides an immediately launchable, native Wayland/X11 desktop application built on GTK3 + Cairo + Pango + HarfBuzz, featuring a custom Cairo-rendered code editor canvas (virtualized lines, syntax highlighting, gutter run markers, git change stripes, minimap, multi-cursor carets, postfix expansion).
     - A future `gpui` feature (`ui-gpui`) plugs directly into `WorkbenchState` + `SceneFrame` without changing a single line of any backend crate (`core`, `index`, `editor`, `lsp`, `dap`, `vcs`, `terminal`, `db`, `docker`, `k8s`, `plugin-host`, `remote`).

## Consequences

- Zero backend crate ever depends on any GUI toolkit (strictly enforced by `Cargo.toml` and CI).
- Headless UI snapshot and keyboard-navigation tests run natively in CI without an X11/Wayland server.
- Developers can launch and dogfood the real desktop IDE immediately on Linux Wayland/X11 today, while keeping the option to adopt GPUI or Slint as a renderer backend once the `UiBackend` boundary is extracted.
