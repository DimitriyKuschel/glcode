# ADR-0002: 3-Tier Plugin Architecture, WIT Contract & Capability Sandbox

- **Status:** Accepted (partially implemented: contract, validation, consent, and installer are done; the WASM runtime, external-process launching, and applying contributions in the desktop app are not)
- **Date:** 2026-12-01
- **References:** [Plugin Development Guide](../PLUGIN_DEVELOPMENT.md), [Plugin SDK Reference](../PLUGIN_SDK.md)

## Context

GLCode must allow third-party developers to add languages, themes, inspections, endpoints, DB/CI/review providers, and panels using only SDK + documentation, without risking host crashes or unauthorized filesystem/network/secret access. Native `.so`/`.dll` plugins are explicitly prohibited (unstable Rust ABI, zero isolation).

## Decision

We implement three progressive tiers in `glcode-plugin-api` and `glcode-plugin-host`:

1. **Tier 1 — Declarative (`plugin.toml`):** zero code execution; contributes themes (TOML), grammars, snippets, keymaps, JSON schemas, project templates, and LSP/DAP server declarations.
2. **Tier 2 — WebAssembly Component Model (`wit/glcode-plugin.wit`):** compiled `.wasm` validated via `wasmparser`, capability-checked before instantiation, metered via fuel/memory budgets, and routed through a capability-enforcing host dispatcher (`FsRead`, `FsWrite`, `Network(domains)`, `Exec(programs)`, `Secrets`).
3. **Tier 3 — External Process (JSON-RPC 2.0 over stdio):** supervised child processes for heavy tools, LSP/DAP servers, and DB drivers, guarded by explicit `Exec` capability and exponential-backoff supervision.

API compatibility uses SemVer (`glcode:plugin@0.1.0`), guaranteeing at least 2 major versions of backward compatibility once 1.0 freezes. Registry packages include SHA-256 checksums and signature metadata.
