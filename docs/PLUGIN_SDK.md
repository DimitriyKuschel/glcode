# GLCode Plugin SDK Reference

> Concise technical specification for `glcode-plugin-api` (API `0.1.0`) and `glcode-plugin-host`.
> For step-by-step tutorials and best practices, see the **[Plugin Development Guide](PLUGIN_DEVELOPMENT.md)**.

> **Implementation status (`0.2.x`):** the plugin contract, manifest validation, capability consent, and the archive installer are implemented, and the desktop app can install, enable, and disable plugins. The app does **not** yet apply plugin contributions (themes, snippets, keymaps, LSP/DAP registrations, commands), has **no WebAssembly runtime** (Tier 2 modules are validated but never executed), and does **not** launch Tier 3 external processes. This document describes the contract plugins are written against; behaviour marked as sandbox enforcement applies once the corresponding runtime ships.

---

## 1. `plugin.toml` Manifest Schema

Defined in [`crates/plugin-api/src/manifest.rs`](../crates/plugin-api/src/manifest.rs).

### Top-Level Fields

| Field | Type | Required | Notes |
| --- | --- | --- | --- |
| `id` | `string` | Yes | 1–128 chars; `[a-z0-9._-]`; no leading/trailing `.` or `..` |
| `name` | `string` | Yes | Non-empty human-readable display name |
| `version` | `SemVer` | Yes | Plugin release version (e.g. `"0.1.0"`) |
| `api_version` | `SemVer` | Yes | Target GLCode Plugin API version (currently `"0.1.0"`) |
| `tier` | `enum` | Yes | `"declarative"` \| `"wasm"` \| `"external_process"` |
| `description` | `string` | No | Summary displayed in Plugins Manager |
| `author` | `string` | No | Author or organization name |
| `license` | `string` | No | SPDX license expression (e.g. `"Apache-2.0 OR MIT"`) |
| `entry` | `string` | Conditional | **Forbidden** for `"declarative"`; relative `.wasm` path for `"wasm"`; executable name for `"external_process"` |
| `capabilities` | `Capability[]` | No | Defaults to `[]` (no privileged permissions) |
| `contributions` | `DeclarativeContributions` | No | Contribution tables listed below |

### `[[capabilities]]` Variants (`tag = "kind"`)

| `kind` | Additional Fields | Risk Level | Enforcement |
| --- | --- | --- | --- |
| `"fs_read"` | — | `low` | Read files strictly inside canonical workspace root |
| `"fs_write"` | — | `medium` | Write/delete files strictly inside canonical workspace root |
| `"network"` | `allowed_domains: string[]` | `medium` | Exact domain or `*.sub.domain` allowlist |
| `"exec"` | `allowed_programs: string[]` | `high` | Exact program string match (rejects path spoofing) |
| `"secrets"` | — | `high` | Plugin-scoped secrets in the private per-user store; auto-masked in logs |

### `[[contributions.*]]` Tables

| Table | Fields |
| --- | --- |
| `contributions.themes` | `id`, `name`, `variant` (`"dark"` \| `"light"` \| `"high_contrast"`), `path` |
| `contributions.snippets` | `language`, `path` |
| `contributions.keymaps` | `id`, `name`, `path`, `base?` |
| `contributions.json_schemas` | `file_match: string[]`, `schema_path` |
| `contributions.project_templates` | `id`, `name`, `language`, `description?`, `command?`, `path?` |
| `contributions.grammars` | `language`, `scope_name`, `extensions: string[]`, `wasm_path?` |
| `contributions.lsp_servers` | `id`, `languages: string[]`, `command`, `args: string[]`, `root_markers: string[]`, `settings: map<string, string>` |
| `contributions.dap_adapters` | `id`, `languages: string[]`, `command`, `args: string[]`, `transport` (`{ kind = "stdio" }` \| `{ kind = "tcp", default_port = <u16> }`) |
| `contributions.commands` | `id`, `title`, `category`, `shortcut?` |
| `contributions.panels` | `id`, `title`, `location` (`"left"` \| `"right"` \| `"bottom"`) |
| `contributions.frameworks` | `id`, `name`, `language`, `root_markers: string[]`, `features: string[]` |

---

## 2. WebAssembly WIT Interface (`glcode:plugin@0.1.0`)

Canonical file: [`crates/plugin-api/wit/glcode-plugin.wit`](../crates/plugin-api/wit/glcode-plugin.wit).

- **`interface types`**: `severity`, `capability`, `position`, `range`, `diagnostic`, `endpoint`, `ui-node`
- **`import host`**:
  - `log(level, message)`
  - `read-workspace-file(rel-path) -> result<string, string>` *(requires `fs-read`)*
  - `write-workspace-file(rel-path, content) -> result<_, string>` *(requires `fs-write`)*
  - `http-fetch(method, url, body) -> result<string, string>` *(requires `network`)*
  - `run-process(program, args) -> result<string, string>` *(requires `exec`)*
  - `register-panel(panel-id, title, root)`
  - `publish-diagnostics(source, items)`
  - `publish-endpoints(items)`
- **`export commands`**: `list-commands()`, `execute-command(command-id, args-json)`
- **`export inspections`**: `analyze-file(rel-path, language, content) -> list<diagnostic>`
- **`export endpoints-provider`**: `discover-endpoints(rel-path, content) -> list<endpoint>`

---

## 3. Declarative UI-DSL (`UiNode`)

Defined in [`crates/plugin-api/src/ui_dsl.rs`](../crates/plugin-api/src/ui_dsl.rs). Tagged JSON (`"kind"` in `snake_case`):

| `kind` | Key Fields |
| --- | --- |
| `"panel"` | `id`, `title`, `children: UiNode[]` |
| `"toolbar"` | `id`, `items: UiNode[]` |
| `"tree"` | `id`, `nodes: TreeItem[]` (`id`, `label`, `icon?`, `action_id?`, `expanded`, `children`) |
| `"table"` | `id`, `columns: string[]`, `rows: string[][]` |
| `"list"` | `id`, `items: ListItem[]` (`id`, `label`, `detail?`, `badge?`, `action_id?`) |
| `"markdown"` | `id`, `content` |
| `"diff"` | `id`, `title`, `old_label`, `new_label`, `unified_diff` |
| `"action_button"` | `id`, `label`, `action_id`, `style` (`primary`\|`secondary`\|`danger`\|`ghost`), `disabled` |
| `"badge"` | `id`, `text`, `tone` (`neutral`\|`info`\|`success`\|`warning`\|`error`) |
| `"key_value"` | `id`, `entries: [{ key, value }]` |

---

## 4. External Process Wire Spec (Tier 3)

Defined in [`crates/plugin-host/src/external.rs`](../crates/plugin-host/src/external.rs):

- **Transport:** `stdin` / `stdout` pipes; `stderr` is captured as plugin logs.
- **Framing:** `Content-Length: <byte-length>\r\n\r\n<UTF-8 JSON-RPC 2.0 payload>`
- **Frame cap:** `MAX_JSONRPC_FRAME_BYTES = 16 MiB` (`16 * 1024 * 1024` bytes)
- **Messages:** Standard JSON-RPC 2.0 `Request` (`jsonrpc: "2.0"`, `id`, `method`, `params?`), `Notification` (no `id`), and `Response` (`id`, `result?`, `error?`).

---

## 5. API Versioning & Registry Verification

- **Compatibility function:** `glcode_plugin_api::check_api_compatibility(host_ver, plugin_req)`
  - Pre-1.0 (`0.x.y`): requires matching minor version and `plugin.patch <= host.patch`.
  - Post-1.0 (`>= 1.0.0`): supports current major plus at least `SUPPORTED_PREVIOUS_MAJORS = 2` prior majors (`N`, `N-1`, `N-2`).
- **Registry integrity:** `RegistryIndex` (JSON) lists `RegistryPluginEntry` items requiring HTTPS `download_url`, 32-byte constant-time verified `sha256` hex digest, and 64-byte `signature_ed25519_hex` when `verified == true`.
