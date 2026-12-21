# Contributing to GLCode

Thank you for your interest in contributing to **GLCode**! Whether you are fixing a bug, improving cross-OS support, optimizing the indexer, adding translations, or building a third-party plugin, your help is welcome.

Please read our [Code of Conduct](CODE_OF_CONDUCT.md) and [Architecture Overview](docs/ARCHITECTURE.md) before starting.

---

## 1. Non-Negotiable Contribution Rules

1. **Clean-room engineering:** Do **not** submit code, icons, themes, trademarks, or assets copied or decompiled from JetBrains or any other proprietary IDE. All code and visual assets must be original or permissively licensed clean-room implementations compatible with `Apache-2.0 OR MIT`.
2. **UI / Backend separation:** Never add GUI crate dependencies (`gtk`, `gdk`, `cairo-rs`, `pango`, etc.) to any of the 14 backend crates (everything except `crates/ui` and `crates/app`). Keep backend APIs pure, deterministic, and serializable.
3. **Dual licensing:** By submitting a pull request, you agree that your contribution is dual-licensed under `Apache-2.0 OR MIT` (see [LICENSE-APACHE](LICENSE-APACHE) and [LICENSE-MIT](LICENSE-MIT)).

---

## 2. Setting Up Your Development Environment

See [docs/PLATFORM_SUPPORT.md](docs/PLATFORM_SUPPORT.md) for exact OS packages (Linux, macOS, Windows WSL2).

```bash
# Fork & clone your fork
git clone https://github.com/<your-username>/glcode.git
cd glcode

# Verify Rust toolchain (rust-toolchain.toml selects stable + rustfmt + clippy)
rustc --version
cargo --version

# Run headless test suite (fastest, zero GUI dependencies)
cargo test --workspace --no-default-features

# Run full test suite (requires GTK3 dev headers)
cargo test --workspace
```

---

## 3. Local Verification Before Opening a PR

Run all checks locally so CI passes on the first try:

```bash
# 1. Formatting
cargo fmt --all -- --check

# 2. Lints (warnings are treated as errors)
cargo clippy --workspace --all-targets -- -D warnings

# 3. Headless tests (verifies zero accidental GUI coupling)
cargo test --workspace --no-default-features

# 4. Full workspace tests
cargo test --workspace

# 5. Performance budgets (if modifying editor, indexer, search, or startup;
#    the GUI first-frame budget needs a display and a default-features build)
cargo build --release
./target/release/glcode bench --files 300 --check-budgets
```

If you have `cargo-deny` installed:

```bash
cargo deny check advisories licenses bans sources
```

---

## 4. Coding & Testing Guidelines

- **Rust style:** Follow standard `rustfmt` formatting and idiomatic Rust (`thiserror` for library error enums, `anyhow` only at top-level CLI boundaries where appropriate, zero `unwrap()` in production paths that parse untrusted files/network input).
- **Indexer resilience:** Never read arbitrarily large files into memory without respecting `ScanConfig::max_file_bytes`, and always handle permission-denied (`EACCES`) directories gracefully.
- **Localization:** If you add or rename a UI string in `crates/core/locales/en.ftl`, add the corresponding key (with identical Fluent placeholders) to all 5 locale files:
  - `crates/core/locales/en.ftl`
  - `crates/core/locales/ru.ftl`
  - `crates/core/locales/de.ftl`
  - `crates/core/locales/fr.ftl`
  - `crates/core/locales/uk.ftl`
- **Commit messages:** Prefer [Conventional Commits](https://www.conventionalcommits.org/):
  - `feat(editor): add column selection expansion`
  - `fix(index): ignore dangling symlinks during workspace scan`
  - `perf(trigram): avoid redundant cloning in posting intersection`
  - `docs(plugins): add Tier 3 JSON-RPC framing example`

---

## 5. Building Language Support via Plugins vs. Core Crates

Not every language needs to live in the core repository! GLCode has a first-class 3-tier plugin system (`glcode-plugin-api` / `glcode-plugin-host`). Before adding a new language or framework directly to `crates/`, check [docs/PLUGIN_DEVELOPMENT.md](docs/PLUGIN_DEVELOPMENT.md) — in many cases, a standalone plugin repository (like the [Ruby & Ruby on Rails plugin](https://github.com/DimitriyKuschel/glcode-ruby-plugin)) is faster to ship, easier to maintain, and cleanly isolated.

---

## 6. Submitting a Pull Request

1. Branch from an up-to-date `0.2.0`, the branch of the next release, and open the PR against it. `main` holds the last release and only takes fixes for it.
2. Keep PRs focused on a single logical change.
3. Fill out the [Pull Request template](.github/PULL_REQUEST_TEMPLATE.md) completely.
4. For large architectural changes, open an issue or draft an ADR in `docs/ADR/` before investing significant implementation time.
