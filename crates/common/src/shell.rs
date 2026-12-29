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
/// A `program` that contains a path separator is checked directly, without searching `PATH`.
/// Only regular files with an execute bit (on Unix) are accepted, so a same-named directory or
/// data file is skipped.
///
/// On Windows a name or path without an executable extension is looked up as `program.exe`,
/// `program.cmd` and `program.bat`: npm installs a `#!/bin/sh` script without an extension next
/// to its `.cmd` wrapper, and `CreateProcess` cannot start the script.
pub fn find_executable(program: &str, extra_dirs: &[PathBuf]) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    if program.contains('/') || program.contains(std::path::MAIN_SEPARATOR) {
        return candidates(PathBuf::from(program)).find(|p| is_executable(p));
    }
    let path_dirs = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    path_dirs
        .iter()
        .chain(extra_dirs.iter())
        .filter(|dir| !dir.as_os_str().is_empty())
        .flat_map(|dir| candidates(dir.join(program)))
        .find(|p| is_executable(p))
}

/// Extensions of the files Windows starts as programs (`CreateProcess` and `cmd.exe`).
#[cfg(windows)]
const WINDOWS_EXECUTABLE_EXTENSIONS: [&str; 3] = ["exe", "cmd", "bat"];

#[cfg(windows)]
fn has_executable_extension(path: &Path) -> bool {
    path.extension().is_some_and(|ext| {
        WINDOWS_EXECUTABLE_EXTENSIONS
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
    })
}

/// The files `program` may name: on Windows `program.exe`, `.cmd` and `.bat` unless it already
/// has one of these extensions, elsewhere just `program`.
fn candidates(program: PathBuf) -> impl Iterator<Item = PathBuf> {
    #[cfg(windows)]
    {
        let with_ext: Vec<PathBuf> = if has_executable_extension(&program) {
            vec![program]
        } else {
            // Appended, not replaced: `python3.12` is looked up as `python3.12.exe`.
            WINDOWS_EXECUTABLE_EXTENSIONS
                .iter()
                .map(|ext| {
                    let mut name = program.clone().into_os_string();
                    name.push(".");
                    name.push(ext);
                    PathBuf::from(name)
                })
                .collect()
        };
        with_ext.into_iter()
    }
    #[cfg(not(windows))]
    {
        std::iter::once(program)
    }
}

/// Returns `true` if `path` is a regular file the current user may execute.
///
/// On Windows that is a file with an `.exe`, `.cmd` or `.bat` extension.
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
    #[cfg(windows)]
    {
        has_executable_extension(path)
    }
    #[cfg(not(any(unix, windows)))]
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

    /// npm's layout on Windows: a `#!/bin/sh` script without an extension next to its `.cmd`
    /// wrapper (#58). The wrapper is found, by name and by path, and starts.
    #[cfg(windows)]
    #[test]
    fn prefers_the_cmd_wrapper_to_an_npm_shell_script() {
        let dir = std::env::temp_dir().join(format!("glcode-find-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = "glcode-test-language-server";
        std::fs::write(dir.join(name), "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(dir.join(format!("{name}.cmd")), "@echo started\r\n").unwrap();
        std::fs::write(dir.join("glcode-tool.v2.exe"), "").unwrap();
        std::fs::write(dir.join("glcode-notes.txt"), "").unwrap();

        let cmd = dir.join(format!("{name}.cmd"));
        let found = find_executable(name, std::slice::from_ref(&dir));
        assert_eq!(found.as_deref(), Some(cmd.as_path()));
        let by_path = dir.join(name);
        assert_eq!(
            find_executable(by_path.to_str().unwrap(), &[]).as_deref(),
            Some(cmd.as_path())
        );
        assert_eq!(
            find_executable(&format!("{name}.CMD"), std::slice::from_ref(&dir)),
            Some(dir.join(format!("{name}.CMD")))
        );
        // The extension is appended, not swapped for the version suffix.
        assert_eq!(
            find_executable("glcode-tool.v2", std::slice::from_ref(&dir)),
            Some(dir.join("glcode-tool.v2.exe"))
        );
        assert!(find_executable("glcode-notes.txt", std::slice::from_ref(&dir)).is_none());

        let out = std::process::Command::new(found.unwrap()).output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "started");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
