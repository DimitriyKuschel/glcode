# Migrating from JetBrains IDEs to GLCode

> Reference guide for feature parity, keyboard shortcuts, and importing existing `.idea` projects.
> GLCode is an independent, clean-room Rust IDE — it does not copy JetBrains branding, icons, themes, or source code, while preserving familiar daily developer workflows.
> JetBrains and the product names below are trademarks of JetBrains s.r.o.; GLCode is not affiliated with JetBrains.

---

## 1. Launching GLCode & Importing `.idea` Projects

Launch the Welcome screen (recent projects list + native folder picker):

```bash
glcode
# or explicitly:
glcode gui
```

Open a specific project immediately (or switch projects anytime via the **Open…** button in the top toolbar):

```bash
glcode /path/to/project
```

Import Run Configurations and Data Sources from an existing `.idea/` folder via the CLI or `Ctrl+Shift+A` → **Import from .idea**:

```bash
glcode import-idea /path/to/project
```

What gets imported:
- `.idea/runConfigurations/*.xml` → `.glcode/run/*.toml`
- `.idea/dataSources.xml` → GLCode database connections (credentials go to GLCode's private per-user store, never into project files)
- Keymap profile: `keymap = "jetbrains"` is enabled by default in `settings.toml` (switchable to `"vscode"`, `"vim"`, or `"emacs"`, with per-action overrides in `keymap_overrides`). The `vim` and `emacs` presets cover single-key shortcuts only: chords such as `Ctrl+X Ctrl+S` and Vim modal editing are not supported yet.

---

## 2. Keyboard Shortcut Mapping (`keymap = "jetbrains"`)

| Action | JetBrains | GLCode (`keymap = "jetbrains"`) |
| --- | --- | --- |
| Search Everywhere (files, classes, symbols, actions, endpoints, text) | `Double Shift` | `Double Shift` |
| Find Action / Command Palette | `Ctrl+Shift+A` | `Ctrl+Shift+A` |
| Find in Files | `Ctrl+Shift+F` | `Ctrl+Shift+F` |
| Replace in Files (with preview) | `Ctrl+Shift+R` | `Ctrl+Shift+R` |
| Go to Declaration / Usages | `Ctrl+B` | `Ctrl+B` |
| Go to Implementation | `Ctrl+Alt+B` | `Ctrl+Alt+B` |
| Go to Class / Type | `Ctrl+N` | `Ctrl+N` |
| Go to File | `Ctrl+Shift+N` | `Ctrl+Shift+N` |
| Go to Symbol | `Ctrl+Alt+Shift+N` | `Ctrl+Alt+Shift+N` |
| Rename Symbol | `Shift+F6` | `Shift+F6` |
| Extract Variable / Method | `Ctrl+Alt+V` / `Ctrl+Alt+M` | `Ctrl+Alt+V` / `Ctrl+Alt+M` |
| Optimize Imports / Reformat Code | `Ctrl+Alt+O` / `Ctrl+Alt+L` | `Ctrl+Alt+O` / `Ctrl+Alt+L` |
| Run / Debug Configuration | `Ctrl+Shift+F10` / `Ctrl+Shift+F9` | `Ctrl+Shift+F10` / `Ctrl+Shift+F9` (Debug currently runs without a debugger) |
| Git Commit | `Ctrl+K` | `Ctrl+K` |
| Embedded Terminal | `Alt+F12` | `Alt+F12` |
| Project Tree / File Structure | `Alt+1` / `Alt+7` | `Alt+1` / `Alt+7` |

---

## 3. Feature Mapping Across JetBrains Products

Debugging (DAP) is not available in the desktop app yet; the debuggers below are what GLCode will drive once it is. See "Library Code, Not Yet in the Desktop App" in the [README](../README.md) for other gaps.

| JetBrains IDE | How It Works in GLCode |
| --- | --- |
| **GoLand** | `glcode-index` (3-layer index + table-driven `t.Run` gutter markers) + `gopls` + `go test -json` test tree + postfix templates (`.rr`, `.err`, `.nn`, `.forr`, etc.); debugger planned: Delve (`dlv dap`) |
| **PhpStorm** | `phpactor` (MIT, default) or Intelephense (via `lsp.php_server`), built-in CodeIgniter 3/4 and Swoole/OpenSwoole endpoints and inspections; debugger planned: Xdebug 3 with Docker path mapping |
| **WebStorm** | `typescript-language-server`, endpoints for Next.js, Nuxt, SvelteKit, and NestJS; debugger planned: `js-debug` |
| **RustRover** | `rust-analyzer`, `rustfmt` formatting, `cargo test` gutter markers; debugger planned: CodeLLDB / `lldb-dap` |
| **PyCharm** | `basedpyright` + `ruff` (diagnostics and formatting), FastAPI/Django endpoints; debugger planned: `debugpy` |
| **DataGrip** | `glcode-db`: SQLite plus PostgreSQL/MySQL/Redis via their CLI clients, schema tree, ER diagram, SQL completion, transactional table editor with SQL preview & export, auto-discovery from `compose.yaml` & `.env` |
| **IntelliJ IDEA Ultimate** | Single binary for all of the above, Eclipse JDT LS, Spring Boot endpoints, GitLab MR/CI, Docker Compose, AI CLI harnesses + MCP server |
| **RubyMine** | A standalone [GLCode Ruby & Ruby on Rails plugin](https://github.com/DimitriyKuschel/glcode-ruby-plugin) declares `ruby-lsp`, `rubocop`, `solargraph`, and `rdbg`; it takes effect once the desktop app applies plugin contributions (not yet implemented) |
