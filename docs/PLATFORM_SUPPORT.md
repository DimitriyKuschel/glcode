# Platform Support & Cross-OS Guide

This guide documents how to build, install, run, and troubleshoot **GLCode** across **Linux**, **macOS**, and **Windows**, along with optional external language toolchains (LSP servers, DAP debuggers, and DevOps CLIs).

---

## Compatibility Matrix

| Capability | Linux (Wayland / X11) | macOS (`arm64` / `x86_64`) | Windows (WSL2 + WSLg) | Windows (Native MSVC/GNU) |
| --- | --- | --- | --- | --- |
| Desktop GUI (`--features gui`, default) | **Primary** (GTK3 + Cairo + Pango) | Expected to work (Homebrew GTK3); not tested in CI | **Supported** (WSLg native Linux window) | Not yet (the binary needs a ConPTY terminal backend) |
| Headless / CLI / MCP / RPC host (`--no-default-features`) | **Primary** | **Supported** (tested in CI) | **Supported** | Not yet as a binary; 13 of the 16 crates compile |
| Embedded PTY Terminal (`glcode-terminal`) | **Supported** (`openpty` / `setsid`) | **Supported** (`openpty` / `setsid`) | **Supported** (inside WSL2) | **Planned** (ConPTY backend) |
| 3-Layer Indexer & Search Everywhere | **Supported** | **Supported** | **Supported** | Library compiles |
| Git VCS (`glcode-vcs`) | **Supported** | **Supported** | **Supported** | Library compiles |
| SQLite / DB Tools (`glcode-db`) | **Supported** | **Supported** | **Supported** | Library compiles (needs `sqlite3` from vcpkg/MSYS2 to link) |
| Docker / Podman Engine API (`glcode-docker`) | **Supported** (Unix socket + CLI) | **Supported** (Docker Desktop / Colima / OrbStack socket + CLI) | **Supported** (WSL2 Docker integration) | Library compiles (CLI only; the socket client is Unix-only) |
| Kubernetes context display (`glcode-k8s`; resources, Helm, Kustomize are library-only) | **Supported** | **Supported** | **Supported** | Library compiles |
| Plugin manager (`glcode-plugin-host`; install, enable, disable) | **Supported** | **Supported** | **Supported** | Library compiles |
| Process RSS Memory Telemetry | **Supported** (`/proc/self/status`) | **Supported** (Mach `task_info`) | **Supported** (`/proc/self/status`) | Graceful `None` |

---

## Linux (Primary Platform)

GLCode is developed and tested primarily on Linux `x86_64` under both **Wayland** and **X11**; `aarch64` is expected to work but is not covered by CI.

### System Dependencies

The Git tools run the system `git` and need **Git 2.34 or newer**: Ubuntu 22.04 ships 2.34.1, Debian 12 2.39, Ubuntu 24.04 2.43. CI runs the `glcode-vcs` tests against the Ubuntu 22.04 package.

#### Ubuntu / Debian (22.04+, Debian 12+)

```bash
# Full desktop IDE (GUI + CLI + headless)
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libsqlite3-dev libgtk-3-dev git

# Headless / server / CI only (no GTK3 required)
sudo apt-get install -y build-essential pkg-config libsqlite3-dev git
```

#### Fedora / RHEL / Rocky / AlmaLinux

```bash
# Full desktop IDE
sudo dnf install -y gcc pkgconf-pkg-config sqlite-devel gtk3-devel git

# Headless only
sudo dnf install -y gcc pkgconf-pkg-config sqlite-devel git
```

#### Arch Linux / EndeavourOS / Manjaro

```bash
# Full desktop IDE
sudo pacman -S --needed base-devel pkgconf sqlite gtk3 git

# Headless only
sudo pacman -S --needed base-devel pkgconf sqlite git
```

#### openSUSE Tumbleweed / Leap

```bash
sudo zypper install -y gcc pkg-config sqlite3-devel gtk3-devel git
```

#### NixOS / Nix Flake Shell

```bash
nix-shell -p rustc cargo pkg-config sqlite gtk3 glib cairo pango gdk-pixbuf atk git
```

### Building & Installing on Linux

```bash
cargo build --release
install -Dm755 target/release/glcode ~/.local/bin/glcode
```

### Desktop Entry (`.desktop`)

On its first start GLCode creates `~/.local/share/applications/glcode.desktop` (under `$XDG_DATA_HOME` if set) and the hicolor icon, so GNOME, KDE Plasma and other freedesktop launchers show it in the dock. The entry carries a `# Managed by GLCode` line and keeps its `Exec=` line for as long as the program in it can be started: starting another build once (a debug build, a worktree, a copy in `/tmp`) does not take it over. When that program is gone, the next GLCode you start takes the entry over. To point the icon at another build, delete the file and start that build.

To write the entry yourself, remove the `# Managed by GLCode` line: GLCode leaves a file without it alone. For example:

```ini
# ~/.local/share/applications/glcode.desktop
[Desktop Entry]
Name=GLCode IDE
Comment=Clean-room polyglot Rust desktop IDE
Exec=/home/YOUR_USER/.local/bin/glcode gui %F
Icon=/path/to/glcode/crates/ui/assets/glcode-icon.png
Terminal=false
Type=Application
Categories=Development;IDE;
StartupWMClass=glcode
```

### Linux Notes

- **Wayland vs. X11:** GTK3 automatically uses Wayland when `WAYLAND_DISPLAY` is set and falls back to X11 otherwise. Force a specific backend with `GDK_BACKEND=wayland` or `GDK_BACKEND=x11`.
- **Docker / Podman sockets:** GLCode discovers `/var/run/docker.sock`, rootless `$XDG_RUNTIME_DIR/docker.sock`, and `$XDG_RUNTIME_DIR/podman/podman.sock` automatically.
- **Settings & Plugin directories (XDG):**
  - User config & settings: `~/.config/glcode/settings.toml`
  - User-installed plugins: `~/.local/share/glcode/plugins/` (or `$XDG_DATA_HOME/glcode/plugins/`)
  - Per-project caches & run configs: `<project>/.glcode/`

---

## macOS (Apple Silicon & Intel)

GLCode builds on macOS (`aarch64-apple-darwin` and `x86_64-apple-darwin`). The headless build is tested in CI; the desktop GUI uses Homebrew's GTK3 (Quartz backend) and is not covered by CI yet.

### System Dependencies (Homebrew)

1. Install Xcode Command Line Tools if not already installed:
   ```bash
   xcode-select --install
   ```
2. Install Rust via [rustup](https://rustup.rs/).
3. Install required libraries via Homebrew:
   ```bash
   # Full desktop GUI + CLI
   brew install pkg-config sqlite gtk+3 librsvg adwaita-icon-theme

   # Headless / CLI / Remote Host only
   brew install pkg-config sqlite
   ```
   `librsvg` and `adwaita-icon-theme` are required for the GUI: Homebrew's `gtk+3` does not depend on them (Linux distributions install both with GTK). Without `librsvg`, gdk-pixbuf cannot decode SVG and no GLCode icon is drawn; without Adwaita, dialogs lack their stock icons.

### Environment Variables (Apple Silicon vs. Intel)

If `pkg-config` does not automatically detect Homebrew's `sqlite` or `gtk+3`:

```bash
# Apple Silicon (/opt/homebrew)
export PKG_CONFIG_PATH="/opt/homebrew/opt/sqlite/lib/pkgconfig:/opt/homebrew/lib/pkgconfig:${PKG_CONFIG_PATH:-}"

# Intel macOS (/usr/local)
export PKG_CONFIG_PATH="/usr/local/opt/sqlite/lib/pkgconfig:/usr/local/lib/pkgconfig:${PKG_CONFIG_PATH:-}"
```

### Building & Running on macOS

```bash
# Desktop GUI build
cargo build --release
./target/release/glcode gui /path/to/project

# Headless / CLI build (no GTK3 required)
cargo build --release --no-default-features
./target/release/glcode doctor /path/to/project
```

### macOS Notes

- **Container runtimes:** `glcode-docker` automatically probes Docker Desktop, **Colima** (`~/.colima/default/docker.sock`), **OrbStack** (`~/.orbstack/run/docker.sock`), and Podman Machine sockets.
- **Process memory telemetry:** read from the Mach kernel (`task_info` with `MACH_TASK_BASIC_INFO`): resident size, peak resident size, and virtual size. On Apple Silicon the virtual size includes the shared system region, so it is several hundred GB even for small processes; that matches Activity Monitor.
- **Native macOS renderer roadmap:** See [ADR-0001](ADR/0001-architecture-and-ui-backend.md) for the planned GPUI renderer backend (`ui-gpui`), which will provide native Metal rendering on macOS without requiring Homebrew GTK3.
- **Settings & Plugin directories:**
  - User config: `~/Library/Application Support/glcode/settings.toml`
  - User-installed plugins: `~/Library/Application Support/glcode/plugins/`

---

## Windows

### Recommended: Windows 10 / 11 with WSL2 + WSLg

Today, the best and fully supported way to run GLCode on Windows is inside **WSL2** (Windows Subsystem for Linux 2). On Windows 11 (and updated Windows 10), **WSLg** displays GLCode's desktop GUI natively alongside regular Windows applications with full clipboard, Wayland/X11 integration, and Unix PTY terminal support.

1. Enable WSL2 and install Ubuntu (PowerShell as Administrator):
   ```powershell
   wsl --install -d Ubuntu
   ```
2. Inside the Ubuntu WSL2 terminal, install prerequisites and build GLCode:
   ```bash
   sudo apt-get update
   sudo apt-get install -y build-essential pkg-config libsqlite3-dev libgtk-3-dev git
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   source "$HOME/.cargo/env"

   git clone https://github.com/DimitriyKuschel/glcode.git
   cd glcode
   cargo build --release
   ```
3. Launch the desktop GUI (renders on Windows via WSLg):
   ```bash
   ./target/release/glcode gui /home/$USER/projects/my-app
   ```

> **Performance tip:** Keep project repositories on the Linux filesystem inside WSL2 (e.g., `~/projects/...`) rather than `/mnt/c/...`: indexing, file watching, and Git are much faster there.

### Native Windows Status (MSVC / GNU)

Native Windows support is **in progress** and currently partial:

- **What compiles natively on Windows today:** 13 of the 16 workspace crates (`glcode-common`, `glcode-core`, `glcode-editor`, `glcode-index`, `glcode-lsp`, `glcode-dap`, `glcode-vcs`, `glcode-db`, `glcode-docker`, `glcode-k8s`, `glcode-plugin-api`, `glcode-plugin-host`, `glcode-remote`). `glcode-terminal`, and therefore `glcode-ui` and the `glcode` binary, do not. CI runs the tests of the pure-Rust subset:
  ```powershell
  cargo test -p glcode-editor -p glcode-index -p glcode-lsp -p glcode-dap -p glcode-vcs -p glcode-docker -p glcode-k8s -p glcode-plugin-api -p glcode-plugin-host -p glcode-remote
  ```
  *(`glcode-core` and `glcode-db` additionally need `sqlite3` from `vcpkg` or MSYS2 MinGW64 to link.)*
- **What currently blocks a full native Windows binary:**
  1. `crates/terminal/src/pty.rs` currently uses POSIX PTY syscalls (`nix`: `openpty`, `setsid`, `TIOCSCTTY`) and does not yet implement a Windows **ConPTY** backend (`CreatePseudoConsole`).
  2. The default `gui` feature uses `gtk-rs` (GTK 3.24), which on native Windows requires an MSYS2 (`mingw-w64-x86_64-gtk3`, `mingw-w64-x86_64-sqlite3`) or `vcpkg` environment.
- **Tracking:** Contributions implementing a `#[cfg(windows)]` ConPTY backend in `glcode-terminal` are warmly welcomed! See [CONTRIBUTING.md](../CONTRIBUTING.md).

---

## Optional Language Toolchains (LSP, DAP, Linters & DevOps)

GLCode works out of the box for editing, syntax highlighting, 3-layer indexing, Search Everywhere, Find/Replace, Git, and SQLite. Installing the external language servers below unlocks semantic intelligence (completion, diagnostics, navigation, refactorings). The debuggers are listed for when DAP support lands in the desktop app; it is not available yet.

| Ecosystem | LSP Server(s) | DAP Debugger | Verification |
| --- | --- | --- | --- |
| **Go** | `gopls` (`go install golang.org/x/tools/gopls@latest`) | `dlv` (`go install github.com/go-delve/delve/cmd/dlv@latest`) | `gopls version && dlv version` |
| **Rust** | `rust-analyzer` (`rustup component add rust-analyzer`) | `lldb-dap` / `codelldb` | `rust-analyzer --version` |
| **TypeScript / JS** | `typescript-language-server` (`npm i -g typescript-language-server typescript`) | `js-debug-adapter` | `typescript-language-server --version` |
| **Python** | `basedpyright` + `ruff` (`pip install basedpyright ruff`) | `debugpy` (`pip install debugpy`) | `basedpyright-langserver --version && ruff --version` |
| **PHP** | `phpactor` (default, MIT) or `intelephense` (configurable via `lsp.php_server`) | Xdebug 3 (`php-debug-adapter`) | `phpactor --version` |
| **Java** | Eclipse `jdtls` | `java-debug-adapter` (JDWP) | `jdtls --version` |
| **Web / Config** | `vscode-html-language-server`, `vscode-css-language-server`, `tailwindcss-language-server`, `yaml-language-server`, `taplo` | — | — |
| **Ruby & Rails** | Declared by the [GLCode Ruby & Rails plugin](https://github.com/DimitriyKuschel/glcode-ruby-plugin) (`ruby-lsp`, `rubocop`, `solargraph`); takes effect once the app applies plugin contributions | `rdbg` (`gem install debug`) | `ruby-lsp --version` |
| **DevOps / VCS** | `git`, `docker` / `podman`, `kubectl`, `helm`, `kustomize` | — | `glcode doctor` |

Run **`glcode doctor [project_dir]`** at any time to audit which SDKs, LSP servers, DAP adapters, and AI CLI harnesses are available on your `PATH`.

---

## Troubleshooting

### `pkg-config` cannot find `gtk+-3.0` or `sqlite3`

- Confirm the development headers package (not just the runtime library) is installed (`libgtk-3-dev` / `gtk3-devel` / `brew install gtk+3`, and `libsqlite3-dev` / `sqlite-devel` / `brew install sqlite`).
- On macOS, export `PKG_CONFIG_PATH` as shown in the macOS section.
- If you do not need the desktop GUI, build with `--no-default-features`.

### The GUI shows no icons (macOS)

- Run `glcode doctor`. If the **Desktop GUI** section reports `SVG icons [missing]`, run `brew install librsvg adwaita-icon-theme`. If it still reports missing, run `gdk-pixbuf-query-loaders --update-cache`.
- GLCode also prints a one-time `gdk-pixbuf has no SVG loader` warning to stderr when it cannot draw an icon.

### GUI window fails to open over SSH or in a container

- Use `glcode headless <dir>` to verify headless workbench rendering without a display server.
- Remote development is not available in the desktop app yet. `glcode host --stdio <dir>` exposes the workspace RPC protocol for experimentation only.

### Slow indexing on large monorepos or Docker bind mounts

- GLCode automatically skips files larger than `10 MB` (`indexer.max_file_size_mb`), ignores `.gitignore` entries, and excludes Docker Compose bind-mount data volumes automatically.
- Add extra excluded directories in `.glcode/settings.toml`:
  ```toml
  [indexer]
  max_file_size_mb = 10
  respect_gitignore = true
  excluded_dirs = ["node_modules", "vendor", "target", "dist", "tmp"]
  ```
