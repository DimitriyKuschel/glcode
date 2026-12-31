# GLCode Maintainers Guide

This handbook documents governance, review standards, issue triage, release engineering, performance gates, security response, and Plugin API compatibility rules for **GLCode** maintainers.

---

## Current Maintainers

GLCode is maintained by **Greenline Software LLC** ([github.com/DimitriyKuschel](https://github.com/DimitriyKuschel)).

- Security reports and Code of Conduct complaints: [security@greenline-software.com](mailto:security@greenline-software.com) (see [SECURITY.md](SECURITY.md))
- Everything else: GitHub issues and discussions

The roles below describe how responsibilities are split as the maintainer team grows.

---

## 1. Governance & Roles

| Role | Responsibilities | Permissions |
| --- | --- | --- |
| **Core Maintainers** | Architecture decisions (ADRs), release sign-off, security disclosure coordination, final PR merge approval, crate ownership | Admin / Maintain on GitHub |
| **Area Maintainers** | Review and approve PRs within specific crates (Editor, Indexer, LSP/DAP, UI, Plugins, DevOps/DB) | Write |
| **Triage Team** | Reproduce issues, apply labels, request missing diagnostics (`glcode doctor`), link duplicates | Triage |
| **Security Responders** | Handle private vulnerability reports via GitHub Security Advisories, coordinate patches and CVE disclosure | Security Advisory access |

### Crate Area Ownership

| Subsystem | Crates | Key Invariants to Guard |
| --- | --- | --- |
| **Core & Settings** | `glcode-common`, `glcode-core` | Restricted Mode defaults, secret masking, 5-locale `.ftl` key/placeholder parity |
| **Editor Engine** | `glcode-editor` | Rope UTF-16 accuracy, <50 ms 10k-line open, <16 ms p99 keystroke, `O(1)` RAM large-file viewer |
| **Indexer & Search** | `glcode-index` | Skip >10 MiB files without loading into RAM, silent `chmod 000` skip with single warning, <50 ms Search Everywhere p95 |
| **Languages & Debug** | `glcode-lsp`, `glcode-dap` | Multi-server priority routing, framed JSON-RPC robustness, Docker path mapping |
| **VCS & Terminal** | `glcode-vcs`, `glcode-terminal` | System `git` CLI mutations, safe PTY teardown, non-blocking I/O |
| **Data & Infra** | `glcode-db`, `glcode-docker`, `glcode-k8s` | Zero plaintext secrets in project files, compose bind-mount auto-exclusion |
| **Plugin Platform** | `glcode-plugin-api`, `glcode-plugin-host` | SemVer N-2 API policy, capability enforcement, zero path-traversal/symlink escapes, no native `.so`/`.dll` loading |
| **Remote & UI** | `glcode-remote`, `glcode-ui`, `glcode-cli` | Zero GUI toolkit dependencies in the 14 backend crates, deterministic headless snapshot tests |

---

## 2. Issue Triage Workflow

Aim to triage new issues within **3 business days**:

1. **Check for Security Content First:** If a public issue discloses a security vulnerability (path traversal, sandbox escape, command injection, secret leak), immediately hide/close the details, move to a private **GitHub Security Advisory**, and notify Security Responders.
2. **Verify Completeness:** Ensure bug reports include OS + windowing system, build mode (`gui` vs `--no-default-features`), GLCode version/SHA, reproduction steps, and `glcode doctor` output when relevant. Apply `needs-info` if key details are missing.
3. **Label Consistently:**
   - **Type:** `bug`, `enhancement`, `documentation`, `perf-regression`, `security`, `question`
   - **OS:** `os/linux`, `os/macos`, `os/windows-wsl`, `os/windows-native`
   - **Area:** `area/core`, `area/editor`, `area/index`, `area/lsp`, `area/dap`, `area/vcs`, `area/terminal`, `area/db`, `area/docker-k8s`, `area/plugins`, `area/remote`, `area/ui`
   - **Priority:** `P0-blocker`, `P1-high`, `P2-normal`, `P3-low`
   - **Contributor routing:** `good first issue`, `help wanted`
4. **Deduplicate:** Link duplicate reports to the canonical tracking issue before closing as `duplicate`.

---

## 3. Pull Request Review Checklist

Every merged PR **must** pass all CI checks and satisfy the following architectural invariants:

- [ ] **Clean-room check:** Zero copied JetBrains (or other proprietary) icons, themes, branding, or source code.
- [ ] **Backend isolation:** No GUI crate (`gtk`, `gdk`, `cairo-rs`, `pango`, `glib`, `gio`, etc.) added to any of the 14 backend crates. Verify `cargo test --workspace --no-default-features` passes.
- [ ] **Formatting & Lints:** `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass with zero warnings.
- [ ] **Test coverage:** New features and bug fixes include unit or integration tests. UI changes maintain deterministic headless tests in `crates/ui`.
- [ ] **Indexer safety:** Any scanner/indexer change preserves the `max_file_bytes` skip without reading into RAM and non-panicking handling of unreadable (`chmod 000`) directories.
- [ ] **Localization parity:** Any new UI string key is added across all 5 bundles in `crates/core/locales/{en,ru,de,fr,uk}.ftl` (enforced by `l10n::tests::all_locale_bundles_have_full_key_and_placeholder_parity`).
- [ ] **Performance gate:** `./target/release/glcode bench --files 300 --check-budgets` passes. The benchmark enforces hard limits only; compare against the reference numbers in `README.md` and investigate any regression above 10%.
- [ ] **Dependency hygiene:** Any new dependency in `Cargo.toml` passes `cargo deny check advisories licenses bans sources` against `deny.toml` (only approved OSI licenses; no wildcard versions; crates.io only).
- [ ] **Docs & ADRs:** User-visible changes update `README.md`, `docs/`, and `CHANGELOG.md` (`[Unreleased]`). Architectural shifts require an ADR under `docs/ADR/`.

### Merge Policy

- Small/focused PRs: **1 approval** from an Area or Core Maintainer.
- Architectural changes, `glcode-plugin-api` / WIT contract changes, security-sensitive changes, or new dependencies: **2 approvals** (at least 1 Core Maintainer).
- Use **Squash and Merge** with a clean Conventional Commit title (`feat(index): ...`, `fix(plugins): ...`, `docs(os): ...`).

---

## 4. Performance Regression Gate

CI runs `./target/release/glcode bench --files 300 --check-budgets` on every PR.

| Metric | Target | Hard Failure Gate |
| --- | --- | --- |
| `cold_start_ms` | `< 1,000 ms` | `>= 2,000 ms` |
| `warm_start_ms` | `< 150 ms` | `>= 400 ms` |
| `instant_open_ms` | `< 50 ms` | `>= 200 ms` |
| `gui_first_frame_ms` (needs a display; skipped in CI) | `< 600 ms` | `>= 1,000 ms` |
| `open_10k_lines_ms` | `< 50 ms` | `>= 150 ms` |
| `keystroke_p99_ms` | `< 16 ms` | `>= 33 ms` |
| `search_everywhere_p95_ms` | `< 50 ms` | `>= 150 ms` |
| `find_in_files_ms` | `< 100 ms` | `>= 1,000 ms` |
| `open_100mb_ms` | Instant | `>= 250 ms` |

Metric names match the keys of `bench-report.json`. Nothing that walks the project tree, runs `git`, reads many files, or rasterises icons may run before the first frame (see `AGENTS.md`).

When a PR triggers a budget failure or a regression above 10% against the README reference numbers:
1. Do **not** relax budgets to make CI green unless justified by a written ADR.
2. Profile with `GLCODE_TRACE_STARTUP=1`, `cargo flamegraph`, or `perf` to identify hot allocations or lock contention.
3. Require a fix or algorithmic optimization before merge.

---

## 5. Plugin API Compatibility & Registry Curation

### SemVer & N-2 Major Window

`crates/plugin-api` (`wit/glcode-plugin.wit`, `PluginManifest`, `UiNode`, `Capability`) is a public contract:

- **Pre-1.0 (`0.x.y`):** Patch releases (`0.1.z`) must be strictly additive and backward-compatible. Minor bumps (`0.2.0`) may introduce breaking WIT/manifest changes only with a migration note in `CHANGELOG.md` and `docs/PLUGIN_SDK.md`.
- **Post-1.0 (`>= 1.0.0`):** `check_api_compatibility` enforces that GLCode hosts continue supporting plugins targeting at least the **2 previous major API versions** (`N`, `N-1`, `N-2`). Breaking changes require bumping the WIT package version (`glcode:plugin@X.0.0`) and maintaining adapters for legacy majors.
- Never remove or weaken capability checks (`FsRead`, `FsWrite`, `Network`, `Exec`, `Secrets`) or archive path-traversal guards.

### Reviewing Community Registry Submissions

Before marking a plugin `verified: true` in the open plugin registry:
1. Verify `download_url` uses `https://` and matches the release artifact.
2. Recompute and match `sha256` against the exact tarball/ZIP archive.
3. Verify the 64-byte Ed25519 signature (`signature_ed25519_hex`).
4. Audit `plugin.toml` capabilities for least privilege (reject unnecessary `Exec` or wildcard `Network` domains).
5. Confirm clean-room compliance and compatible open-source license metadata.

---

## 6. Release Engineering

GLCode follows **Semantic Versioning** (`MAJOR.MINOR.PATCH`) and supports three update channels: `stable`, `beta`, and `nightly`.

### Step-by-Step Release Checklist

1. **Freeze & Verify `main`:**
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace --no-default-features
   cargo test --workspace
   cargo deny check advisories licenses bans sources
   cargo build --release
   ./target/release/glcode bench --files 300 --check-budgets
   ```
2. **Bump Version:**
   - Update `[workspace.package] version` in root `Cargo.toml`, and for a minor or major bump also the `version` of the internal crates in `[workspace.dependencies]` (`0.1.0` does not match `0.2.0`).
   - Update `Cargo.lock` via `cargo check --workspace`.
   - Move `[Unreleased]` entries in `CHANGELOG.md` under `## [X.Y.Z] - YYYY-MM-DD`.
3. **Tag & Push:**
   ```bash
   git checkout -b release/vX.Y.Z
   git commit -am "chore(release): prepare vX.Y.Z"
   # Open PR, merge to main after green CI
   git tag -s vX.Y.Z -m "GLCode vX.Y.Z"
   git push origin vX.Y.Z
   ```
4. **GitHub Release Pipeline (`.github/workflows/release.yml`):**
   - Automatically builds release binaries for Linux `x86_64` (GUI & headless) and macOS `arm64` (headless), generates `.sha256` checksums, and creates a **draft** GitHub Release.
   - Review the generated release notes, verify checksums, and publish the release.
5. **Post-Release:**
   - Announce notable changes, breaking plugin API updates, and contributor credits.
   - Open a fresh `[Unreleased]` section in `CHANGELOG.md` if needed.

---

## 7. Security Response

- Monitor `cargo deny` advisory results weekly and on every PR.
- Acknowledge private vulnerability reports (GitHub Security Advisories or security@greenline-software.com) within **48 hours**.
- Develop and verify fixes in a private GitHub Security Advisory fork.
- Release a patched version with SHA-256 checksums and publish the advisory simultaneously.

---

## 8. Becoming or Stepping Down as a Maintainer

- **Nomination:** Any contributor with a sustained track record of high-quality PRs, helpful code reviews, and adherence to GLCode's clean-room and architectural standards may be nominated by a Core Maintainer and approved by lazy consensus among existing Core Maintainers.
- **Emeritus Status:** Maintainers who step back due to time constraints are gratefully listed as Emeritus Maintainers and may return to active status at any time.
