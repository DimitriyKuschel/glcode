# Indexer Design Notes: IntelliJ Platform Concepts and GLCode's Hybrid Indexer

> **Clean-room boundary:** JetBrains GoLand's Go plugin is closed-source. JetBrains, IntelliJ, and GoLand are trademarks of JetBrains s.r.o.; GLCode is not affiliated with JetBrains. In keeping with GLCode's clean-room engineering policy (zero copied branding, icons, themes, or proprietary code; functional compatibility only), this analysis relies exclusively on **public primary sources** — the official IntelliJ Platform SDK documentation, the open-source `JetBrains/intellij-community` repository (Apache-2.0), public GoLand user documentation, and `golang/tools/gopls` design documentation — paired with empirical benchmarks of GLCode's Rust implementation.

---

## 1. How the IntelliJ Platform Achieves Instant Navigation (Public Sources)

JetBrains IDEs built on the **IntelliJ Platform** use an **eager indexing + lazy syntax tree** architecture, which differs fundamentally from pure-LSP editors:

### 1.1 Virtual File System (VFS) and Program Structure Interface (PSI)
- **Virtual File System (VFS):** A unified file layer with a persistent snapshot of the workspace tree and incremental change tracking (`VirtualFile`). Source: IntelliJ Platform SDK — *Virtual File System*.
- **Program Structure Interface (PSI):** Syntactic and semantic tree model (`PsiFile`, `PsiElement`) powering navigation, inspections, and refactorings. Source: IntelliJ Platform SDK — *Program Structure Interface (PSI)*.

### 1.2 Stub Trees and Stub Indexes
- Building full ASTs for hundreds of thousands of project and dependency files is too expensive in memory and CPU.
- During indexing, a **Stub Tree** captures only externally visible declarations (packages, types, interfaces, function/method signatures) while skipping function bodies via fast brace counting at the lexer level.
- Public extension points: `IStubFileElementType`, `StubBasedPsiElement`, `AbstractStubIndex`, `StringStubIndexExtension`, `com.intellij.stubIndex`.

### 1.3 File-Based Indexes, `TrigramIndex`, `IdIndex`, and `DumbAware`
- **`FileBasedIndexExtension` / `ScalarIndexExtension`:** Map/Reduce per-file incremental indexes.
- **`TrigramIndex`:** Splits file text into 3-character sequences and maintains an inverted index `trigram → set of files`. During *Find in Files*, query trigrams intersect posting lists so only candidate files are scanned on disk.
- **`IdIndex`:** Maps identifiers to files for fast *Find Usages*.
- **Dumb Mode vs. Smart Mode (`DumbAware`):** While background indexing runs (Dumb Mode), semantic features wait while `DumbAware` components (typing, file navigation, actions, trigram text search) stay completely responsive.

### 1.4 Search Everywhere (`SeItemsProvider`)
- `Double Shift` unifies Files, Classes/Types, Symbols, Actions, Endpoints, and Text with CamelHump ranking (e.g., `NTS` → `NewTokenService`).
- Modern IntelliJ Platform versions migrated from `SearchEverywhereContributor` to **`SeItemsProvider`** to decouple backend data providers from frontend rendering for remote development — matching GLCode's UI/backend separation.

### 1.5 Gutter Run Line Markers & Go Table-Driven Tests
- `RunLineMarkerContributor` attaches Run/Debug gutter icons to `func main()`, `Test*`, `Benchmark*`, `Fuzz*`, and `Example*`.
- For **table-driven tests**, recognizing a slice or map of test structs paired with `t.Run(tc.name, ...)` attaches individual gutter markers per subtest case and executes `go test -json -run ^TestName$/^subtest_name$`.

### 1.6 Postfix Completion & Live Templates
- `PostfixTemplate` rewrites an already-typed expression left of a dot (`expr.if`, `expr.nn`, `expr.forr`, `call().rr`) into idiomatic language syntax while preserving indentation.

### 1.7 Comparison: GoLand vs. `gopls` vs. GLCode Hybrid Architecture

| Aspect | JetBrains GoLand | `gopls` (Go LSP) | GLCode (Hybrid Rust Architecture) |
| --- | --- | --- | --- |
| Symbol indexing | Proprietary PSI + disk Stubs | Lazy `Snapshot` + `filecache` (`xrefs`, `methodsets`) | Custom 3-layer Rust indexer (`glcode-index`) + binary cache `.glcode/index.bin` |
| Full-text search | `TrigramIndex` + `DumbAware` | Outside LSP scope | Inverted `TrigramIndex` with shortest-first list intersection |
| Deep semantics (types, definition, hover, refactors) | Built-in Go PSI engine | Compiler-grade `go/types` over LSP | Live LSP 3.17+ client (`glcode-lsp`) talking to `gopls` |
| Run & Debug | `RunLineMarkerContributor` → `go test` / `Delve` | Partial code lenses | Indexed `RunLineMarker` (including table-driven `t.Run`) → `go test -json` tree + `.glcode/run/*.toml` (DAP debugging not wired into the GUI yet) |
| UI / Core separation | Split Mode / `SeItemsProvider` | External JSON-RPC process | 14 UI-free backend crates + versioned `bincode` RPC (`glcode-remote`) |

---

## 2. Implementation Mapping in GLCode

| Crate / Module | Role | Capabilities |
| --- | --- | --- |
| `crates/index/src/scanner.rs` | VFS Scanner | Respects `.gitignore`, skips files `> 10 MiB` without reading into RAM, silently skips unreadable (`chmod 000`) directories with a single warning entry |
| `crates/index/src/symbols.rs` | Stub Builder & Symbol Index | Fast lexical Go extractor skipping regular function bodies + direct `t.Run(...)` and table-driven subtest detection (`[]struct` & `map[string]struct`) + Rust/TS/JS/PHP/Python/Java extractors |
| `crates/index/src/trigram.rs` | `TrigramIndex` | Case-insensitive inverted trigram index with ascending-size posting list intersection and pruning stats (`pruned_percent`) |
| `crates/index/src/metadata.rs` | `RunLineMarker` & Run Configs | `go.mod` / `go.work` parser, gutter markers (`GoMain`, `GoTest`, `GoSubtest`, `GoBenchmark`, `GoFuzz`, `GoExample`), `.glcode/run/*.toml` export |
| `crates/index/src/search.rs` | Search Everywhere (`DumbAware`) | Pluggable `SearchProvider` trait, DP CamelHump matcher with highlight indices, Dumb Mode support |
| `crates/index/src/persistence.rs` | Binary Index Cache | Atomic binary serialization to `.glcode/index.bin` with `ContentHash` incremental reuse and an extractor fingerprint that invalidates caches from other versions |
| `crates/editor/src/postfix.rs` | Postfix Completion | Language-aware postfix templates (`.if`, `.not`, `.nn`, `.nil`, `.err`, `.rr`, `.var`, `.for`, `.forr`, `.ret`, `.log`, `.len`, `.par`, etc.) with balanced delimiters and preserved indentation |
| `crates/lsp/src/client.rs` | Live LSP Client | Framed JSON-RPC 2.0 client (`Content-Length`) supporting `initialize`, `didOpen`, `definition`, `hover`, `workspace/symbol`, multi-server routing |
| `crates/lsp/src/test_runner.rs` | Structured Test Runner | Executes `go test -json` / `cargo test` / `pytest`, builds `Package → Test → Subtest` tree, generates **Rerun Failed Tests** filters |
| `crates/app/src/main.rs` | CLI & Benchmark Gate | `glcode` commands: `gui`, `headless`, `host`, `mcp`, `index`, `search`, `find`, `replace`, `endpoints`, `markers`, `test`, `postfix`, `gopls-probe`, `bench` |

---

## 3. Empirical Benchmarks (`glcode bench`)

Reproduce locally with:

```bash
cargo build --release
./target/release/glcode bench --files 300 --check-budgets
./target/release/glcode bench --files 1000
```

| Metric | Target Budget | 300 Go files (~27k LOC) | 1,000 Go files (~91k LOC) |
| --- | --- | --- | --- |
| Initial 3-layer index build | `< 60,000 ms` | `~6 ms` | `~18 ms` |
| Binary cache save (`.glcode/index.bin`) | — | `~0.6 ms` (~611 KiB) | `~1.4 ms` (~2.0 MiB) |
| Warm cache load + stat verification | — | `~4.7 ms` (100% reused) | `~16 ms` (100% reused) |
| Instant open from the cache (GUI path) | `< 50 ms` | `~3 ms` | `~9 ms` |
| Incremental refresh (1 modified file) | — | `~2 ms` | `~6 ms` |
| Search Everywhere (p95) | `< 50 ms` | `~3.5 ms` | `~12 ms` |
| Find in Files (trigram pruned) | `< 100 ms` | `~0.3 ms` (83% pruned) | `~0.3 ms` (95% pruned) |
| Open 10,000-line file + highlighting | `< 50 ms` | `~10 ms` | `~9 ms` |
| Open 100 MiB file (`O(1)` RAM lazy viewer) | `< 250 ms` | `~5 ms` | `~5 ms` |

Measured on a Linux development machine with a release build; absolute numbers vary by hardware.
