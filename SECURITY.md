# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.1.x` (current `main`) | Yes |

---

## Reporting a Vulnerability

**Please do not report security vulnerabilities through public GitHub issues.**

Report them privately through either channel:

1. **GitHub Security Advisories (preferred):** open the repository's **Security** tab → **Advisories** → **Report a vulnerability**, or go to <https://github.com/DimitriyKuschel/glcode/security/advisories/new>.
2. **Email:** [security@greenline-software.com](mailto:security@greenline-software.com).

Please include:

- A description of the vulnerability and the affected crate(s) or feature.
- Minimal reproduction steps or a proof-of-concept input (for example a crafted plugin archive, `plugin.toml`, `.glcode/` project file, or workspace fixture).
- The impact you expect (path traversal, command execution, secret disclosure, denial of service, …).

### Response Timeline

- **Acknowledgment:** within **48 hours**
- **Triage and severity assessment:** within **5 business days**
- **Fix and advisory:** as soon as a verified patch is ready (target `< 14 days` for High/Critical issues)

---

## Security Model

GLCode opens arbitrary source trees, so a repository must never be able to run code or read secrets just because it was opened.

1. **Restricted Mode (workspace trust).** Until a project is trusted, GLCode does not load its `.glcode/settings.toml` or saved data sources, and does not start language servers, run configurations, `docker compose up`, AI agents or AI review, or integrations. Project settings can never weaken user-level protections (for example AI secret exclusions or the indexer file-size limit).
2. **Secrets.**
   - Database passwords and integration tokens are kept in a per-user private store (an owner-only `0600` file under the user data directory, written atomically) or referenced from environment variables. GLCode does not use the OS keychain yet.
   - Stored secrets are scoped to the workspace that saved them, and integration tokens are only sent to the origin they were configured for.
   - Secret-looking values (tokens, `Authorization` headers, credentials in URLs, JSON `"token"`/`"password"` fields) are masked in run output, terminal and agent output, and text sent to AI CLIs (`glcode-core::security::mask_secrets`).
3. **Process execution.** Commands are built from argument vectors; values passed through a shell use single-quote quoting. `sudo` runs require explicit confirmation. Git runs with `GIT_TERMINAL_PROMPT=0` and a fixed locale so it can never block the UI waiting for a password.
4. **MCP server and RPC host.** `glcode mcp` and `glcode host` confine file access to the workspace root (absolute paths, `..` and symlink escapes are rejected); the MCP server also refuses files matching the AI secret-exclusion globs.
5. **Plugins.**
   - Native `.so` / `.dll` / `.dylib` plugins are not supported.
   - Tier 1 (declarative) plugins contain no code; asset paths must stay inside the plugin directory.
   - Requested capabilities (`FsRead`, `FsWrite`, `Network`, `Exec`, `Secrets`) are shown to the user and must be approved before a plugin stays installed.
   - Archive installation (`.glcode-plugin`, `.zip`, `.tar.gz`) rejects `..` traversal, absolute paths, symlinks and hardlinks, verifies ZIP CRCs, and caps the real unpacked size at 64 MiB.
   - Registry entries require HTTPS URLs and a matching SHA-256 checksum; packages count as verified only after Ed25519 signature verification.
   - Tier 2 (WebAssembly) modules are validated with `wasmparser`, but GLCode has no WASM runtime yet, and Tier 3 (external-process) plugins are not launched by the desktop app.
6. **Supply chain.** Dependencies come from crates.io only and are checked with [`cargo-deny`](deny.toml) (advisories, licenses, bans, sources) in CI.
