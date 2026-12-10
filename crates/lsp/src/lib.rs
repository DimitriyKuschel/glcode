//! `glcode-lsp`: multi-server LSP 3.17+ JSON-RPC 2.0 client, polyglot test runners,
//! and LCOV/Cobertura code coverage engine.

pub mod client;
pub mod coverage;
pub mod json;
pub mod manager;
pub mod polyglot_tests;
pub mod registry;
pub mod test_runner;

pub use client::{
    resolve_server_binary, FileChangeKind, LspClient, LspCodeAction, LspCompletionItem,
    LspDiagnostic, LspDocumentHighlight, LspInlayHint, LspLocation, LspParameterInfo,
    LspPrepareRename, LspSignatureHelp, LspSignatureInfo, LspSymbolInfo, LspTextEdit,
    LspWorkspaceEdit, PublishedDiagnostics, WatchedFileChange,
};
pub use coverage::{parse_cobertura_xml, parse_lcov, CoverageReport, FileCoverage};
pub use manager::{LspEvent, LspManager, ServerState, ServerStatus};
pub use registry::{builtin_lsp_servers, servers_for_language, LspServerSpec};
pub use test_runner::{GoTestRunner, TestCaseNode, TestStatus, TestTree};
