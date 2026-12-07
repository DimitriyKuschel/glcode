use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned by WSL2 path translation or command building helpers.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum WslError {
    #[error("WSL distro name must not be empty or contain invalid characters: '{0}'")]
    InvalidDistro(String),
    #[error("invalid Windows path for WSL conversion: '{0}'")]
    InvalidWindowsPath(String),
    #[error(
        "invalid Linux path for WSL conversion (expected absolute path starting with '/'): '{0}'"
    )]
    InvalidLinuxPath(String),
    #[error("WSL command program must not be empty")]
    EmptyProgram,
}

/// Runtime state of a WSL2 distribution reported by `wsl.exe -l -v`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WslState {
    Running,
    Stopped,
    Unknown(String),
}

/// Installed WSL2 Linux distribution metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WslDistro {
    pub name: String,
    pub version: u8,
    pub state: WslState,
    pub is_default: bool,
}

/// Result of translating a Windows path to a WSL Linux path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranslatedWslPath {
    /// Distro name if explicitly embedded in `\\wsl$\<distro>\...` or supplied as default.
    pub distro: Option<String>,
    /// Equivalent POSIX path inside WSL (e.g. `/home/user/proj` or `/mnt/c/Users/dev`).
    pub linux_path: String,
}

/// Command specification for launching a binary inside WSL2 via `wsl.exe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WslCommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl WslCommandSpec {
    pub fn to_command_line(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(self.program.clone());
        for arg in &self.args {
            if arg.chars().any(char::is_whitespace) {
                parts.push(format!("\"{}\"", arg.replace('"', "\\\"")));
            } else {
                parts.push(arg.clone());
            }
        }
        parts.join(" ")
    }
}

/// Parse output of `wsl.exe --list --verbose` (`wsl.exe -l -v`).
///
/// Strips embedded NUL bytes produced when UTF-16LE output from `wsl.exe` is decoded lossily.
pub fn parse_wsl_list_verbose(raw: &str) -> Vec<WslDistro> {
    let cleaned = raw.replace('\0', "");
    let mut distros = Vec::new();

    for (idx, line) in cleaned.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if idx == 0 && trimmed.to_ascii_uppercase().contains("NAME") {
            continue;
        }

        let (is_default, rest) = if let Some(after_star) = trimmed.strip_prefix('*') {
            (true, after_star.trim())
        } else {
            (false, trimmed)
        };

        let cols: Vec<&str> = rest.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }

        let name = cols[0].to_string();
        let state = match cols[1].to_ascii_lowercase().as_str() {
            "running" => WslState::Running,
            "stopped" => WslState::Stopped,
            other => WslState::Unknown(other.to_string()),
        };
        let version = cols[2].parse::<u8>().unwrap_or(2);

        distros.push(WslDistro {
            name,
            version,
            state,
            is_default,
        });
    }

    distros
}

/// Convert a Windows path (`\\wsl$\Ubuntu\home\...`, `\\wsl.localhost\Ubuntu\...`, or `C:\...`)
/// into a WSL Linux path (`/home/...` or `/mnt/c/...`).
pub fn windows_to_wsl_path(
    win_path: &str,
    default_distro: Option<&str>,
) -> Result<TranslatedWslPath, WslError> {
    let trimmed = win_path.trim();
    if trimmed.is_empty() {
        return Err(WslError::InvalidWindowsPath(win_path.to_string()));
    }

    // Normalize slashes for prefix matching.
    let slash_norm = trimmed.replace('\\', "/");

    // Case 1: WSL UNC path (`//wsl$/<distro>/...` or `//wsl.localhost/<distro>/...`)
    let unc_rest = strip_ascii_prefix_ignore_case(&slash_norm, "//wsl$/")
        .or_else(|| strip_ascii_prefix_ignore_case(&slash_norm, "//wsl.localhost/"));

    if let Some(after_prefix) = unc_rest {
        let (distro, remainder) = match after_prefix.find('/') {
            Some(pos) => (&after_prefix[..pos], &after_prefix[pos..]),
            None => (after_prefix, "/"),
        };
        if distro.is_empty() {
            return Err(WslError::InvalidWindowsPath(win_path.to_string()));
        }
        let linux_path = if remainder.is_empty() {
            "/".to_string()
        } else {
            remainder.to_string()
        };
        return Ok(TranslatedWslPath {
            distro: Some(distro.to_string()),
            linux_path,
        });
    }

    // Case 2: Windows drive path (`C:\Users\dev` or `C:/Users/dev` or `C:`)
    let bytes = slash_norm.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_lowercase();
        let rest = &slash_norm[2..];
        let trimmed_rest = rest.trim_start_matches('/');
        let linux_path = if trimmed_rest.is_empty() {
            format!("/mnt/{drive}")
        } else {
            format!("/mnt/{drive}/{trimmed_rest}")
        };
        return Ok(TranslatedWslPath {
            distro: default_distro.map(str::to_string),
            linux_path,
        });
    }

    Err(WslError::InvalidWindowsPath(win_path.to_string()))
}

/// Convert a WSL Linux path (`/home/...` or `/mnt/c/...`) into a Windows path
/// (`\\wsl$\<distro>\home\...` or `C:\...`).
pub fn wsl_to_windows_path(linux_path: &str, distro: &str) -> Result<String, WslError> {
    validate_distro(distro)?;
    let trimmed = linux_path.trim();
    if !trimmed.starts_with('/') {
        return Err(WslError::InvalidLinuxPath(linux_path.to_string()));
    }

    // Check `/mnt/<single-letter>` or `/mnt/<single-letter>/...`
    if let Some(after_mnt) = trimmed.strip_prefix("/mnt/") {
        let mut chars = after_mnt.chars();
        if let Some(drive) = chars.next() {
            if drive.is_ascii_alphabetic() {
                let rest = chars.as_str();
                if rest.is_empty() || rest == "/" {
                    return Ok(format!("{}:\\", drive.to_ascii_uppercase()));
                }
                if let Some(sub) = rest.strip_prefix('/') {
                    let win_sub = sub.replace('/', "\\");
                    return Ok(format!("{}:\\{}", drive.to_ascii_uppercase(), win_sub));
                }
            }
        }
    }

    // Native WSL Linux filesystem path -> `\\wsl$\<distro>\...`
    let rel = trimmed.trim_start_matches('/');
    if rel.is_empty() {
        Ok(format!("\\\\wsl$\\{}\\", distro.trim()))
    } else {
        Ok(format!(
            "\\\\wsl$\\{}\\{}",
            distro.trim(),
            rel.replace('/', "\\")
        ))
    }
}

/// Build a `wsl.exe` invocation for running a program inside a WSL2 distribution.
pub fn build_wsl_command(
    distro: &str,
    working_dir: Option<&str>,
    program: &str,
    args: &[&str],
) -> Result<WslCommandSpec, WslError> {
    validate_distro(distro)?;
    if program.trim().is_empty() {
        return Err(WslError::EmptyProgram);
    }

    let mut cmd_args = vec!["-d".to_string(), distro.trim().to_string()];
    if let Some(cwd) = working_dir {
        if !cwd.trim().is_empty() {
            cmd_args.push("--cd".to_string());
            cmd_args.push(cwd.trim().to_string());
        }
    }
    cmd_args.push("--".to_string());
    cmd_args.push(program.trim().to_string());
    for arg in args {
        cmd_args.push((*arg).to_string());
    }

    Ok(WslCommandSpec {
        program: "wsl.exe".to_string(),
        args: cmd_args,
    })
}

/// Build a `wsl.exe` launch command starting `glcode host --stdio` inside a WSL2 workspace.
pub fn build_wsl_host_command(
    distro: &str,
    workspace_linux_path: &str,
) -> Result<WslCommandSpec, WslError> {
    if !workspace_linux_path.trim().starts_with('/') {
        return Err(WslError::InvalidLinuxPath(workspace_linux_path.to_string()));
    }
    build_wsl_command(
        distro,
        Some(workspace_linux_path),
        "glcode",
        &["host", "--stdio", "--workspace", workspace_linux_path],
    )
}

fn validate_distro(distro: &str) -> Result<(), WslError> {
    let trimmed = distro.trim();
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains('/')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(WslError::InvalidDistro(distro.to_string()));
    }
    Ok(())
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() || !s.is_char_boundary(prefix.len()) {
        return None;
    }
    if s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_windows_and_wsl_paths_bidirectionally() {
        // UNC \\wsl$ -> Linux -> Windows
        let from_unc =
            windows_to_wsl_path(r"\\wsl$\Ubuntu\home\korsar\projects\glcode", None).unwrap();
        assert_eq!(from_unc.distro.as_deref(), Some("Ubuntu"));
        assert_eq!(from_unc.linux_path, "/home/korsar/projects/glcode");

        let back_to_win = wsl_to_windows_path(&from_unc.linux_path, "Ubuntu").unwrap();
        assert_eq!(back_to_win, r"\\wsl$\Ubuntu\home\korsar\projects\glcode");

        // Modern \\wsl.localhost variant
        let from_localhost =
            windows_to_wsl_path(r"\\wsl.localhost\Ubuntu-22.04\srv\app", None).unwrap();
        assert_eq!(from_localhost.distro.as_deref(), Some("Ubuntu-22.04"));
        assert_eq!(from_localhost.linux_path, "/srv/app");

        // Windows drive path C:\... -> /mnt/c/... -> C:\...
        let from_drive =
            windows_to_wsl_path(r"C:\Users\dev\Documents\repo", Some("Ubuntu")).unwrap();
        assert_eq!(from_drive.distro.as_deref(), Some("Ubuntu"));
        assert_eq!(from_drive.linux_path, "/mnt/c/Users/dev/Documents/repo");

        let back_to_drive = wsl_to_windows_path(&from_drive.linux_path, "Ubuntu").unwrap();
        assert_eq!(back_to_drive, r"C:\Users\dev\Documents\repo");

        // Drive root edge case
        assert_eq!(
            windows_to_wsl_path(r"D:\", None).unwrap().linux_path,
            "/mnt/d"
        );
        assert_eq!(wsl_to_windows_path("/mnt/d", "Ubuntu").unwrap(), r"D:\");
    }

    #[test]
    fn parses_wsl_list_and_builds_launch_commands() {
        let sample = "  NAME            STATE           VERSION\n* Ubuntu-22.04    Running         2\n  Debian          Stopped         2\n";
        let distros = parse_wsl_list_verbose(sample);
        assert_eq!(distros.len(), 2);
        assert!(distros[0].is_default);
        assert_eq!(distros[0].name, "Ubuntu-22.04");
        assert_eq!(distros[0].state, WslState::Running);
        assert_eq!(distros[0].version, 2);
        assert_eq!(distros[1].name, "Debian");
        assert_eq!(distros[1].state, WslState::Stopped);

        let cmd = build_wsl_host_command("Ubuntu-22.04", "/home/dev/app").expect("wsl host cmd");
        assert_eq!(cmd.program, "wsl.exe");
        assert_eq!(
            cmd.to_command_line(),
            "wsl.exe -d Ubuntu-22.04 --cd /home/dev/app -- glcode host --stdio --workspace /home/dev/app"
        );
    }
}
