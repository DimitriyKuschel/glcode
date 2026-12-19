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
use std::io;
use std::path::{Path, PathBuf};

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

/// `fs::canonicalize` without the Windows verbatim prefix (`\\?\C:\...`).
///
/// External tools such as `git` (MSYS) cannot open verbatim paths, so a repository root or a
/// file under it passed to them as an argument must use the plain `C:\...` form. On other
/// platforms this is exactly `fs::canonicalize`.
pub fn canonicalize_plain(path: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(path).map(strip_verbatim_prefix)
}

/// Turns `\\?\C:\dir` into `C:\dir` and `\\?\UNC\server\share` into `\\server\share`;
/// other paths, and paths too long for the plain form (MAX_PATH), are returned unchanged.
pub fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(verbatim_to_plain) {
        Some(plain) if plain.len() < 260 => PathBuf::from(plain),
        _ => path,
    }
}

/// The plain spelling of a Windows verbatim path, whatever its length; `None` for other paths.
/// For text given to other programs (URIs, globs). Use [`strip_verbatim_prefix`] for a path
/// that will be opened: Windows opens a path longer than MAX_PATH only in the verbatim form.
pub fn verbatim_to_plain(path: &str) -> Option<String> {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return Some(format!(r"\\{rest}"));
    }
    path.strip_prefix(r"\\?\")
        .filter(|r| r.len() >= 3 && r.as_bytes()[1] == b':' && r.as_bytes()[2] == b'\\')
        .map(str::to_string)
}

#[cfg(test)]
mod verbatim_tests {
    use super::*;

    #[test]
    fn strips_windows_verbatim_prefixes_only() {
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\a\repo")),
            PathBuf::from(r"C:\Users\a\repo")
        );
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from(r"\\?\UNC\srv\share\x")),
            PathBuf::from(r"\\srv\share\x")
        );
        // Devices and non-drive verbatim paths stay as they are.
        let dev = PathBuf::from(r"\\?\Volume{1}\x");
        assert_eq!(strip_verbatim_prefix(dev.clone()), dev);
        assert_eq!(
            strip_verbatim_prefix(PathBuf::from("/home/u/repo")),
            PathBuf::from("/home/u/repo")
        );
    }
}
