## Summary

<!-- Describe what this PR changes and why. Link related issues: Fixes #123 -->

## Area(s) Changed

- [ ] Core (`glcode-core`)
- [ ] Editor (`glcode-editor`)
- [ ] Indexer & Search (`glcode-index`)
- [ ] LSP / DAP (`glcode-lsp`, `glcode-dap`)
- [ ] VCS / Terminal (`glcode-vcs`, `glcode-terminal`)
- [ ] DB / Docker / Kubernetes (`glcode-db`, `glcode-docker`, `glcode-k8s`)
- [ ] Plugins (`glcode-plugin-api`, `glcode-plugin-host`)
- [ ] Remote / UI / CLI (`glcode-remote`, `glcode-ui`, `glcode-cli`)
- [ ] Documentation / CI / Tooling

## Verification Checklist

- [ ] **Clean-room compliance:** Zero copied JetBrains or proprietary branding, icons, themes, or code.
- [ ] **Backend isolation:** No GUI dependencies added to the 14 backend crates.
- [ ] `cargo fmt --all -- --check` passes.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes with zero warnings.
- [ ] `cargo test --workspace --no-default-features` passes.
- [ ] `cargo test --workspace` passes (if touching UI / GUI code).
- [ ] `./target/release/glcode bench --files 300 --check-budgets` passes (if touching startup, editor, indexer, or search).
- [ ] All 5 Fluent locale files (`en`, `ru`, `de`, `fr`, `uk`) updated if UI text strings changed.
- [ ] Documentation and `CHANGELOG.md` updated where applicable.

## Test Evidence / Notes

<!-- Paste relevant test or benchmark output, or screenshots for UI changes. -->
