//! Per-user GLCode directories, resolved the same way by every crate.
//!
//! - config: `$GLCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/glcode`, else the platform config
//!   directory (`~/.config/glcode` on Linux) — settings, integrations, secrets vaults;
//! - data: `$GLCODE_DATA_DIR`, else the platform local data directory
//!   (`~/.local/share/glcode` on Linux) — state SQLite, installed plugins.
//!
//! The environment overrides make it possible to run the IDE (and tests) against a throwaway
//! profile without touching the user's real files.

use std::env;
use std::path::PathBuf;

fn non_empty_env(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// GLCode's per-user configuration directory.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = non_empty_env("GLCODE_CONFIG_DIR") {
        return Some(dir);
    }
    if let Some(xdg) = non_empty_env("XDG_CONFIG_HOME") {
        return Some(xdg.join("glcode"));
    }
    dirs::config_dir().map(|d| d.join("glcode"))
}

/// GLCode's per-user data directory.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = non_empty_env("GLCODE_DATA_DIR") {
        return Some(dir);
    }
    dirs::data_local_dir().map(|d| d.join("glcode"))
}

/// Path of a file inside [`config_dir`].
pub fn config_file(name: &str) -> Option<PathBuf> {
    config_dir().map(|d| d.join(name))
}

/// Path of a file inside [`data_dir`].
pub fn data_file(name: &str) -> Option<PathBuf> {
    data_dir().map(|d| d.join(name))
}
