# GLCode Plugin Development Guide

This guide walks you through designing, building, testing, packaging, and distributing plugins for **GLCode**. For concise schema and protocol tables, see the companion [Plugin SDK Reference](PLUGIN_SDK.md) and [ADR-0002](ADR/0002-plugin-wit-and-sandbox.md).

> **Implementation status (`0.1.x`):** the plugin contract, manifest validation, capability consent, and the archive installer are implemented, and the desktop app can install, enable, and disable plugins. The app does **not** yet apply plugin contributions (themes, snippets, keymaps, LSP/DAP registrations, commands), has **no WebAssembly runtime** (Tier 2 modules are validated but never executed), and does **not** launch Tier 3 external processes. This document describes the contract plugins are written against; behaviour marked as sandbox enforcement applies once the corresponding runtime ships.

---

## 1. Three-Tier Plugin Architecture

GLCode strictly prohibits native dynamic-library plugins (`.so`, `.dll`, `.dylib`) because they expose an unstable ABI and zero memory/permission isolation. Instead, GLCode offers **three progressive tiers** backed by `glcode-plugin-api` and `glcode-plugin-host`:

| Tier | `tier` in `plugin.toml` | Execution Model | Best For | Isolation |
| --- | --- | --- | --- | --- |
| **Tier 1: Declarative** | `"declarative"` | Zero executable code — static `plugin.toml` + assets | Color themes, snippets, keymaps, JSON schemas, project templates, grammar declarations, LSP/DAP server registrations, framework metadata | Pure data; asset paths sandboxed inside plugin dir |
| **Tier 2: WebAssembly** | `"wasm"` | WebAssembly Component Model (`wit/glcode-plugin.wit`) or core `.wasm` module | Custom static inspections, endpoint/route extractors, command handlers, UI-DSL panels, lightweight parsers | `wasmparser` verification and explicit capability checks; memory & fuel caps planned with the runtime |
| **Tier 3: External Process** | `"external_process"` | Supervised child process speaking `Content-Length` JSON-RPC 2.0 over stdio | Heavy language analyzers, framework intelligence daemons (e.g., Ruby/Rails routes & inspections), database drivers, external tool wrappers | OS process boundary + mandatory exact `Capability::Exec` allowlist |

> **Rule of thumb:** Start with **Tier 1** if an existing LSP server + DAP adapter + snippets + schemas cover your needs. Reach for **Tier 2 (WASM)** when you need portable, sandboxed custom logic (inspections, route discovery, commands). Use **Tier 3 (External Process)** when you need native OS integration, multi-threading, or an independent long-lived language service.

---

## 2. Capability & Permission Model

Every privileged operation requires an explicit declaration in `[[capabilities]]` inside `plugin.toml`. GLCode presents human-readable consent prompts with risk levels during installation, and `glcode-plugin-host` rejects any undeclared host call or WASM import at load/run time.

```toml
# Read files inside the active workspace (Low risk; blocks .., absolute paths, and symlink escapes)
[[capabilities]]
kind = "fs_read"

# Create, modify, or delete files inside the active workspace (Medium risk)
[[capabilities]]
kind = "fs_write"

# Outbound HTTPS requests restricted to an explicit allowlist (Medium risk)
# Supports exact hosts ("api.example.com") and subdomain wildcards ("*.example.com")
[[capabilities]]
kind = "network"
allowed_domains = ["rubygems.org", "*.example.com"]

# Execute specific binaries (High risk; exact program name match prevents path spoofing)
[[capabilities]]
kind = "exec"
allowed_programs = ["ruby-lsp", "rubocop", "rdbg"]

# Plugin-scoped secret storage in GLCode's private per-user store (High risk; auto-redacted from logs)
[[capabilities]]
kind = "secrets"
```

### Security Invariants Enforced by the Sandbox

- **No path spoofing on `exec`:** Allowing `"ruby-lsp"` allows launching `"ruby-lsp"`, **not** `"/tmp/malicious/ruby-lsp"`.
- **No domain spoofing on `network`:** `"*.example.com"` matches `"api.example.com"` and `"a.b.example.com"`, but **not** `"example.com"` or `"evilexample.com"`.
- **No workspace escape on `fs_read`/`fs_write`:** Relative `..`, absolute paths, NUL bytes, and symlinks pointing outside the canonical workspace root are rejected with `SandboxError::PathTraversal`.
- **Automatic log scrubbing:** Any secret value injected into `SandboxedHostContext` is automatically replaced with `***REDACTED***` in plugin logs.

---

## 3. Tutorial: Building a Tier 1 Declarative Plugin

Tier 1 plugins execute no code and can be installed directly from a folder, `plugin.toml`, `.glcode-plugin` (ZIP), or `.tar.gz`.

### Step 1: Create the Directory Layout

```text
my-language-pack/
├── plugin.toml
├── themes/
│   └── midnight-aurora.toml
├── snippets/
│   └── mylang.json
├── keymaps/
│   └── mylang.toml
└── schemas/
    └── myconfig.schema.json
```

### Step 2: Write `plugin.toml`

Plugin IDs must be 1–128 characters containing only ASCII lowercase letters, digits, `.`, `-`, or `_` (no leading/trailing `.` or `..`).

```toml
id = "acme.lang.mylang"
name = "MyLang Support"
version = "0.1.0"
api_version = "0.1.0"
tier = "declarative"
description = "LSP, DAP, snippets, schema, and theme for MyLang"
author = "Your Name"
license = "MIT"

[[capabilities]]
kind = "fs_read"

[[capabilities]]
kind = "exec"
allowed_programs = ["mylang-lsp", "mylang-dap"]

[[contributions.grammars]]
language = "mylang"
scope_name = "source.mylang"
extensions = ["mlg"]

[[contributions.lsp_servers]]
id = "mylang-lsp"
languages = ["mylang"]
command = "mylang-lsp"
args = ["--stdio"]
root_markers = ["mylang.toml"]

[contributions.lsp_servers.settings]
diagnostics = "strict"

[[contributions.dap_adapters]]
id = "mylang-dap"
languages = ["mylang"]
command = "mylang-dap"
args = ["--dap"]
transport = { kind = "stdio" }

[[contributions.themes]]
id = "acme.midnight-aurora"
name = "Midnight Aurora"
variant = "dark"
path = "themes/midnight-aurora.toml"

[[contributions.snippets]]
language = "mylang"
path = "snippets/mylang.json"

[[contributions.keymaps]]
id = "acme.mylang-keys"
name = "MyLang Shortcuts"
path = "keymaps/mylang.toml"
base = "jetbrains"

[[contributions.json_schemas]]
file_match = ["mylang.config.json", ".mylang/*.json"]
schema_path = "schemas/myconfig.schema.json"

[[contributions.project_templates]]
id = "mylang.starter"
name = "MyLang Starter App"
language = "mylang"
description = "Create a new MyLang project"
command = "mylang new"

[[contributions.commands]]
id = "mylang.test.all"
title = "MyLang: Run All Tests"
category = "MyLang"
shortcut = "Ctrl+Shift+T"

[[contributions.panels]]
id = "acme.mylang.inspector"
title = "MyLang Inspector"
location = "bottom"
```

### Step 3: Create the Clean-Room Theme TOML (`themes/midnight-aurora.toml`)

Every custom theme must define all `[ui]` and `[syntax]` hex tokens (matching `glcode_core::themes::Theme`):

```toml
id = "acme.midnight-aurora"
name = "Midnight Aurora"
appearance = "Dark"

[ui]
window_bg = "#10161D"
panel_bg = "#141C25"
editor_bg = "#18222C"
gutter_bg = "#131B23"
border = "#253445"
text_primary = "#E4EEF7"
text_muted = "#7D95AD"
accent = "#4CC9F0"
selection_bg = "#20435C"
active_line_bg = "#1D2A38"
error = "#F26D78"
warning = "#F2C14E"
success = "#45D9B5"
info = "#5CC8FF"
git_added = "#45D9B5"
git_modified = "#5CC8FF"
git_deleted = "#F26D78"

[syntax]
keyword = "#C792EA"
type_name = "#45D9B5"
function = "#68B5FF"
string = "#A4E082"
number = "#FFAE6B"
comment = "#667E94"
operator = "#95B0C9"
attribute = "#F2C14E"
variable = "#E4EEF7"
constant = "#FF8B7E"
tag = "#F27983"
property = "#7ED3FF"
```

### Step 4: Validate Locally with the GLCode CLI

```bash
glcode plugins ./my-language-pack
```

GLCode parses `plugin.toml`, checks API compatibility against `CURRENT_API_VERSION` (`0.1.0`), verifies every referenced asset path stays inside the plugin directory, validates JSON schemas, and prints the loaded plugin list.

---

## 4. Tutorial: Building a Tier 2 WebAssembly Plugin (WIT)

Tier 2 plugins compile to `.wasm` (Component Model or core module) targeting [`crates/plugin-api/wit/glcode-plugin.wit`](../crates/plugin-api/wit/glcode-plugin.wit).

### WIT World (`glcode:plugin@0.1.0`)

Your component implements `world glcode-extension`:
- **Imports (`host`):** `log`, `read-workspace-file`, `write-workspace-file`, `http-fetch`, `run-process`, `register-panel`, `publish-diagnostics`, `publish-endpoints`
- **Exports:**
  - `commands`: `list-commands()`, `execute-command(command-id, args-json)`
  - `inspections`: `analyze-file(rel-path, language, content) -> list<diagnostic>`
  - `endpoints-provider`: `discover-endpoints(rel-path, content) -> list<endpoint>`

### Compiling to `wasm32-wasip2`

- **Rust:**
  ```bash
  cargo install cargo-component
  cargo component build --release --target wasm32-wasip2
  cp target/wasm32-wasip2/release/my_plugin.wasm ./plugin.wasm
  ```
- **TypeScript / JavaScript:**
  ```bash
  npx @bytecodealliance/jco componentize src/index.ts \
    --wit crates/plugin-api/wit/glcode-plugin.wit \
    -o plugin.wasm
  ```
- **Go (TinyGo):**
  ```bash
  tinygo build -target=wasip2 -o plugin.wasm .
  ```

### Manifest for a WASM Plugin

```toml
id = "acme.wasm.routes"
name = "Custom Route Inspector"
version = "0.1.0"
api_version = "0.1.0"
tier = "wasm"
entry = "plugin.wasm"
description = "Discovers framework routes and runs static inspections inside WASM"
author = "Acme Dev"
license = "Apache-2.0"

[[capabilities]]
kind = "fs_read"
```

### Sandbox Limits (`WasmSandboxConfig`)

Before instantiation, `glcode-plugin-host` validates the `.wasm` binary with `wasmparser`:
- **Max binary size:** `16 MiB` default (`max_module_bytes`)
- **Max linear memory:** `256` pages (`16 MiB`, `max_memory_pages`)
- **Execution fuel budget:** `1,000,000` units default (`fuel_limit`; configured today, enforced once the WASM runtime ships)
- **Import policy:** Only `glcode:plugin/host`, `glcode:plugin/types`, safe WASI clocks/random, and capability-gated WASI filesystem/socket/HTTP imports are permitted. Arbitrary native/libc/env imports are rejected immediately.

---

## 5. Tutorial: Building a Tier 3 External Process Plugin

Tier 3 plugins run as supervised OS child processes communicating over **stdin/stdout** using **`Content-Length`-framed JSON-RPC 2.0** (identical framing to LSP), with diagnostic logs written to **stderr**.

### Manifest Requirements

1. Set `tier = "external_process"`.
2. Set `entry = "<executable-name>"` (resolved via `PATH` or installed alongside the plugin).
3. **Mandatory:** Declare a matching `Capability::Exec` entry containing the **exact** `entry` string — otherwise `PluginHost` and `ExternalPluginProcess::spawn` refuse to register or launch the plugin.

```toml
id = "glcode.plugin.ruby-rails"
name = "Ruby & Ruby on Rails Support"
version = "0.1.0"
api_version = "0.1.0"
tier = "external_process"
entry = "glcode-ruby-rails"
description = "Full Ruby and Ruby on Rails language, framework, routing, inspection, and RSpec support"
author = "GLCode Contributors"
license = "Apache-2.0 OR MIT"

[[capabilities]]
kind = "fs_read"

[[capabilities]]
kind = "exec"
allowed_programs = [
    "glcode-ruby-rails",
    "ruby-lsp",
    "rubocop",
    "solargraph",
    "rdbg",
    "bundle",
    "ruby",
    "rails",
    "rspec",
]
```

### Wire Framing Protocol (`Content-Length` JSON-RPC 2.0)

Every message on stdin/stdout uses HTTP-style headers followed by UTF-8 JSON bytes (max frame size: **16 MiB**):

```text
Content-Length: 74\r\n
\r\n
{"jsonrpc":"2.0","id":1,"method":"endpoints/discover","params":{"rel_path":"config/routes.rb","content":"..."}}
```

Response:

```text
Content-Length: 149\r\n
\r\n
{"jsonrpc":"2.0","id":1,"result":{"endpoints":[{"method":"GET","path":"/articles","handler":"articles#index","framework":"Ruby on Rails","rel_path":"config/routes.rb","line":4}]}}
```

Write all diagnostic/startup logs to **`stderr`** (never `stdout`, which is reserved strictly for JSON-RPC frames). `ExternalPluginProcess` automatically captures `stderr` lines into `captured_logs()`.

### Recommended RPC Methods for Language / Framework Plugins

| Method | Direction | Purpose |
| --- | --- | --- |
| `initialize` | Host → Plugin | Handshake with workspace root & API version; returns server capabilities |
| `ping` | Host → Plugin | Health check (`{"status": "pong"}`) |
| `commands/list` | Host → Plugin | Enumerate dynamic commands |
| `commands/execute` | Host → Plugin | Run a command (`command_id`, `args`) |
| `endpoints/discover` | Host → Plugin | Parse route files and return GLCode `endpoint` records |
| `inspections/analyze` | Host → Plugin | Analyze a source file and return GLCode `diagnostic` records |
| `navigation/related` | Host → Plugin | Resolve framework-related files (e.g., MVC model ↔ controller ↔ view ↔ spec) |
| `markers/discover` | Host → Plugin | Return gutter test/run line markers |
| `panels/render` | Host → Plugin | Return a declarative `UiNode` JSON tree for a contributed tool panel |
| `shutdown` | Host → Plugin | Graceful termination |

> **Full Reference Implementation:** See the standalone **[GLCode Ruby & Ruby on Rails Plugin](https://github.com/DimitriyKuschel/glcode-ruby-plugin)** for a complete, production-structured Tier 3 Rust external plugin with zero third-party crate dependencies, Rails route parsing, 8 static inspections, MVC/RSpec navigation, RSpec/Minitest gutter markers, UI-DSL panels, snippets, schemas, theme, and integration tests.

---

## 6. Building Tool Panels with the Declarative UI-DSL

Plugins render rich tool panels without coupling to GTK3, GPUI, or any native widget library by emitting **`UiNode` JSON** (defined in `crates/plugin-api/src/ui_dsl.rs`).

Supported `kind` values:
- `panel` — Container with `id`, `title`, `children`
- `toolbar` — Horizontal bar with `id`, `items`
- `tree` — Hierarchical tree (`nodes: [{ id, label, icon, action_id, expanded, children }]`)
- `table` — Tabular grid (`columns`, `rows`)
- `list` — Interactive list (`items: [{ id, label, detail, badge, action_id }]`)
- `markdown` — Rendered Markdown (`content`)
- `diff` — Unified diff viewer (`title`, `old_label`, `new_label`, `unified_diff`)
- `action_button` — Clickable trigger (`label`, `action_id`, `style`: `primary|secondary|danger|ghost`, `disabled`)
- `badge` — Status pill (`text`, `tone`: `neutral|info|success|warning|error`)
- `key_value` — Metadata list (`entries: [{ key, value }]`)

Example JSON payload:

```json
{
  "kind": "panel",
  "id": "rails.routes",
  "title": "Rails Routes",
  "children": [
    {
      "kind": "toolbar",
      "id": "rails-routes-toolbar",
      "items": [
        {
          "kind": "action_button",
          "id": "btn-refresh",
          "label": "Refresh Routes",
          "action_id": "rails.routes.refresh",
          "style": "primary",
          "disabled": false
        },
        {
          "kind": "badge",
          "id": "route-count",
          "text": "12 routes",
          "tone": "info"
        }
      ]
    },
    {
      "kind": "table",
      "id": "routes-table",
      "columns": ["Method", "Path", "Controller#Action", "File"],
      "rows": [
        ["GET", "/articles", "articles#index", "config/routes.rb:4"],
        ["POST", "/articles", "articles#create", "config/routes.rb:4"]
      ]
    }
  ]
}
```

---

## 7. Packaging, Installing & Testing Plugins

### Supported Local Install Formats

GLCode's installer (`crates/plugin-host/src/installer.rs`) accepts all of the following via the **Plugins Manager** dialog in the GUI or `WorkbenchState::install_plugin_from_file`:

1. **`*.glcode-plugin` / `*.zip`** — ZIP archive (STORE or DEFLATE) containing `plugin.toml` at root or inside a single top-level directory, plus all assets.
2. **`*.tar.gz` / `*.tgz`** — Gzipped USTAR TAR archive containing `plugin.toml` and assets.
3. **`plugin.toml`** — Standalone manifest file (automatically copies all relative assets referenced in the manifest from its parent directory).
4. **`*.wasm`** — Standalone WASM binary (or paired with a sibling `plugin.toml`).

**Archive security rules enforced on install:**
- Maximum unpacked size: **64 MiB**
- Maximum entries: **2,048**
- Symlinks and hardlinks inside archives are **rejected**
- Path traversal (`..`, absolute paths, Windows prefixes, NUL bytes) is **rejected**
- Staged validation runs in an isolated shadow `PluginHost` before touching the user's plugin directory (`~/.local/share/glcode/plugins/` on Linux, `~/Library/Application Support/glcode/plugins/` on macOS)

### Creating a `.glcode-plugin` Package

```bash
# From inside your plugin repository root:
zip -r my-plugin-0.1.0.glcode-plugin plugin.toml themes/ snippets/ keymaps/ schemas/
sha256sum my-plugin-0.1.0.glcode-plugin > my-plugin-0.1.0.glcode-plugin.sha256
```

### Testing Checklist for Plugin Authors

1. **Manifest & asset check:** Run `glcode plugins /path/to/your-plugin` and confirm exit code `0` and your plugin listed as `Enabled`.
2. **GUI install smoke test:** Open GLCode → **Plugins** (toolbar button or `Ctrl+Shift+A` → *Plugins*) → **Install from File…** → select your `.glcode-plugin` or `plugin.toml`.
3. **Permission audit:** Review the capability prompts generated for your manifest and remove any unused permissions.
4. **Tier 2 / Tier 3 automated tests:** Write unit tests covering parsers/inspections and end-to-end tests exercising the WIT exports or `Content-Length` JSON-RPC stdio round-trips.

---

## 8. Versioning & Publishing to the Open Registry

- **SemVer Compatibility (`api_version`):** Set `api_version = "0.1.0"` for the current pre-1.0 series. Once GLCode Plugin API reaches `1.0.0`, hosts guarantee backward compatibility with at least the **2 previous major API versions** (`N`, `N-1`, `N-2`).
- **Registry Index Entry (`RegistryPluginEntry`):** To submit a release to the open git-hosted plugin registry:
  ```json
  {
    "id": "glcode.plugin.ruby-rails",
    "name": "Ruby & Ruby on Rails Support",
    "version": "0.1.0",
    "api_version": "0.1.0",
    "download_url": "https://github.com/DimitriyKuschel/glcode-ruby-plugin/releases/download/v0.1.0/glcode-plugin-ruby-rails-0.1.0.glcode-plugin",
    "sha256": "<64-hex-char-sha256-digest>",
    "signature_ed25519_hex": "<128-hex-char-ed25519-signature>",
    "verified": true
  }
  ```
- Non-HTTPS URLs, invalid SHA-256 digests, or verified entries without a valid 64-byte Ed25519 signature are automatically rejected by `RegistryPluginEntry::validate()`.
