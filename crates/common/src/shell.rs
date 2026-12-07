//! POSIX shell quoting and executable lookup.

use std::env;
use std::path::{Path, PathBuf};

/// Quotes `s` for a POSIX shell so it is passed through as one literal word.
///
/// Uses single quotes, which disable every expansion (`$`, backticks, `!`, globbing); an
/// embedded `'` is written as `'\''`. Plain words made only of safe characters are returned
/// unquoted for readability.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '.' | '/' | ':' | '=' | '+' | ',' | '@' | '%')
        })
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Joins `argv` into a single shell command line with every element quoted.
pub fn shell_join<I, S>(argv: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    argv.into_iter()
        .map(|a| shell_quote(a.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Finds an executable named `program` on `PATH` (plus `extra_dirs`, searched afterwards).
///
/// A `program` that contains a path separator is checked as-is. Only regular files with an
/// execute bit (on Unix) are accepted, so a same-named directory or data file is skipped.
pub fn find_executable(program: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    if program.contains('/') || program.contains(std::path::MAIN_SEPARATOR) {
        let p = PathBuf::from(program);
        return is_executable(&p).then_some(p);
    }
    let path_dirs = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    for dir in path_dirs.iter().chain(extra_dirs.iter()) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        for ext in ["exe", "cmd", "bat"] {
            let c = candidate.with_extension(ext);
            if is_executable(&c) {
                return Some(c);
            }
        }
    }
    None
}

/// Returns `true` if `path` is a regular file the current user may execute.
pub fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_disables_expansion() {
        assert_eq!(shell_quote("plain-arg_1.txt"), "plain-arg_1.txt");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("P@ss$word"), "'P@ss$word'");
        assert_eq!(shell_quote("$(rm -rf ~)"), "'$(rm -rf ~)'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("a!b"), "'a!b'");
        assert_eq!(shell_join(["echo", "a b", "c"]), "echo 'a b' c");
    }

    #[cfg(unix)]
    #[test]
    fn finds_sh_and_skips_missing() {
        assert!(find_executable("sh", &[]).is_some());
        assert!(find_executable("definitely-not-a-real-binary-xyz", &[]).is_none());
        assert!(find_executable("/bin/sh", &[]).is_some());
    }
}
