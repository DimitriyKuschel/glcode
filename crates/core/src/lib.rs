//! `glcode-core`: workspace host engine, settings, themes, keymaps, localization,
//! SQLite workspace state & project trust, run configs, security/supervisor,
//! linters (SARIF), HTTP client, profiler, GitLab MR/CI, AI agent harnesses & MCP server,
//! JetBrains `.idea` importer, and the built-in web server for browser previews.

pub mod agent_chat;
pub mod agent_run;
pub mod agent_team;
pub mod agents;
pub mod gitlab;
pub mod http_client;
pub mod idea_import;
pub mod integrations;
pub mod keymaps;
pub mod l10n;
pub mod linters;
pub mod profiler;
pub mod project;
pub mod run_config;
pub mod security;
pub mod settings;
pub mod state;
pub mod themes;
pub mod web_server;
