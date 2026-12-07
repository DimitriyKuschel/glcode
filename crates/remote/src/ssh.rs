use serde::{Deserialize, Serialize};
use thiserror::Error;

/// URI scheme for GLCode SSH remote workspaces.
pub const REMOTE_SSH_SCHEME: &str = "remote+ssh://";

/// Errors raised while constructing SSH commands or translating `remote+ssh://` URIs.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SshError {
    #[error("SSH host must not be empty or contain invalid characters: '{0}'")]
    InvalidHost(String),
    #[error("SSH user contains invalid characters: '{0}'")]
    InvalidUser(String),
    #[error("invalid remote SSH URI '{uri}': {reason}")]
    InvalidUri { uri: String, reason: String },
    #[error("port forward list must not be empty for an SSH tunnel")]
    NoPortForwards,
}

/// SSH connection target for running the GLCode workspace host remotely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshTarget {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    pub remote_path: String,
}

impl SshTarget {
    /// Validate target fields against whitespace or option-injection attacks.
    pub fn validate(&self) -> Result<(), SshError> {
        let host = self.host.trim();
        if host.is_empty()
            || host.starts_with('-')
            || host.chars().any(char::is_whitespace)
            || host.contains('\0')
        {
            return Err(SshError::InvalidHost(self.host.clone()));
        }

        if let Some(user) = &self.user {
            let u = user.trim();
            if u.is_empty()
                || u.starts_with('-')
                || u.chars().any(char::is_whitespace)
                || u.contains('@')
                || u.contains('\0')
            {
                return Err(SshError::InvalidUser(user.clone()));
            }
        }
        Ok(())
    }

    /// Format `[user@]host` destination argument.
    pub fn destination(&self) -> String {
        match &self.user {
            Some(user) if !user.trim().is_empty() => {
                format!("{}@{}", user.trim(), self.host.trim())
            }
            _ => self.host.trim().to_string(),
        }
    }
}

/// Local-to-remote TCP port forward rule (`-L local_port:remote_host:remote_port`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshPortForward {
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
}

/// Executable command specification ready to pass to `std::process::Command`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshCommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl SshCommandSpec {
    /// Render a shell-readable preview command line.
    pub fn to_command_line(&self) -> String {
        let mut parts = Vec::with_capacity(self.args.len() + 1);
        parts.push(self.program.clone());
        for arg in &self.args {
            if arg
                .chars()
                .any(|c| c.is_whitespace() || c == '\'' || c == '"')
            {
                parts.push(shell_single_quote(arg));
            } else {
                parts.push(arg.clone());
            }
        }
        parts.join(" ")
    }
}

/// SSH remote workspace backend generating stdio-RPC and port-forwarding SSH commands
/// as well as bidirectional `remote+ssh://host/path` <-> `/path` URI translation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshRemoteBackend {
    pub target: SshTarget,
    pub remote_binary: String,
    pub connect_timeout_secs: u32,
}

impl SshRemoteBackend {
    pub fn new(target: SshTarget) -> Self {
        Self {
            target,
            remote_binary: "glcode".to_string(),
            connect_timeout_secs: 15,
        }
    }

    pub fn with_remote_binary(mut self, binary: impl Into<String>) -> Self {
        self.remote_binary = binary.into();
        self
    }

    /// Build the SSH stdio-forwarding command launching `glcode host --stdio` on the remote host.
    pub fn stdio_host_command(&self) -> Result<SshCommandSpec, SshError> {
        self.target.validate()?;

        let mut args = self.common_ssh_args();
        args.push("--".to_string());
        args.push(self.target.destination());

        let mut remote_cmd = format!("{} host --stdio", self.remote_binary.trim());
        let remote_path = self.target.remote_path.trim();
        if !remote_path.is_empty() {
            remote_cmd.push_str(" --workspace ");
            remote_cmd.push_str(&shell_single_quote(remote_path));
        }
        args.push(remote_cmd);

        Ok(SshCommandSpec {
            program: "ssh".to_string(),
            args,
        })
    }

    /// Build a non-interactive SSH TCP port-forwarding tunnel command (`ssh -N -L ...`).
    pub fn tunnel_command(&self, forwards: &[SshPortForward]) -> Result<SshCommandSpec, SshError> {
        self.target.validate()?;
        if forwards.is_empty() {
            return Err(SshError::NoPortForwards);
        }

        let mut args = vec!["-N".to_string()];
        args.extend(self.common_ssh_args());
        args.push("-o".to_string());
        args.push("ExitOnForwardFailure=yes".to_string());

        for fwd in forwards {
            args.push("-L".to_string());
            args.push(format!(
                "{}:{}:{}",
                fwd.local_port,
                fwd.remote_host.trim(),
                fwd.remote_port
            ));
        }

        args.push("--".to_string());
        args.push(self.target.destination());

        Ok(SshCommandSpec {
            program: "ssh".to_string(),
            args,
        })
    }

    /// Translate an absolute remote filesystem path (`/srv/app`) to `remote+ssh://[user@]host[:port]/srv/app`.
    pub fn to_remote_uri(&self, remote_path: &str) -> Result<String, SshError> {
        self.target.validate()?;
        let normalized_path = normalize_remote_path(remote_path);
        let mut authority = self.target.destination();
        if let Some(port) = self.target.port {
            authority.push(':');
            authority.push_str(&port.to_string());
        }
        Ok(format!("{REMOTE_SSH_SCHEME}{authority}{normalized_path}"))
    }

    /// Translate a `remote+ssh://...` URI belonging to this backend back to its remote POSIX path.
    pub fn from_remote_uri(&self, uri: &str) -> Result<String, SshError> {
        let (parsed_target, path) = parse_remote_uri(uri)?;
        if !parsed_target.host.eq_ignore_ascii_case(&self.target.host) {
            return Err(SshError::InvalidUri {
                uri: uri.to_string(),
                reason: format!(
                    "URI host '{}' does not match backend host '{}'",
                    parsed_target.host, self.target.host
                ),
            });
        }
        Ok(path)
    }

    fn common_ssh_args(&self) -> Vec<String> {
        let mut args = vec![
            "-o".to_string(),
            "BatchMode=yes".to_string(),
            "-o".to_string(),
            format!("ConnectTimeout={}", self.connect_timeout_secs),
            "-o".to_string(),
            "ServerAliveInterval=30".to_string(),
            "-o".to_string(),
            "ServerAliveCountMax=3".to_string(),
        ];

        if let Some(port) = self.target.port {
            args.push("-p".to_string());
            args.push(port.to_string());
        }

        if let Some(identity) = &self.target.identity_file {
            let trimmed = identity.trim();
            if !trimmed.is_empty() {
                args.push("-i".to_string());
                args.push(trimmed.to_string());
                args.push("-o".to_string());
                args.push("IdentitiesOnly=yes".to_string());
            }
        }

        args
    }
}

/// Parse `remote+ssh://[user@]host[:port]/path` into `(SshTarget, "/path")`.
pub fn parse_remote_uri(uri: &str) -> Result<(SshTarget, String), SshError> {
    let rest = uri
        .strip_prefix(REMOTE_SSH_SCHEME)
        .ok_or_else(|| SshError::InvalidUri {
            uri: uri.to_string(),
            reason: format!("expected scheme '{REMOTE_SSH_SCHEME}'"),
        })?;

    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };

    if authority.is_empty() {
        return Err(SshError::InvalidUri {
            uri: uri.to_string(),
            reason: "missing authority/host".to_string(),
        });
    }

    let (user, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (Some(u.to_string()), hp),
        None => (None, authority),
    };

    let (host, port) = if let Some((h, p_str)) = host_port.rsplit_once(':') {
        let port = p_str.parse::<u16>().map_err(|_| SshError::InvalidUri {
            uri: uri.to_string(),
            reason: format!("invalid port '{p_str}'"),
        })?;
        (h.to_string(), Some(port))
    } else {
        (host_port.to_string(), None)
    };

    let remote_path = normalize_remote_path(path_part);
    let target = SshTarget {
        host,
        user,
        port,
        identity_file: None,
        remote_path: remote_path.clone(),
    };
    target.validate()?;

    Ok((target, remote_path))
}

fn normalize_remote_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return "/".to_string();
    }
    if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    }
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_stdio_and_tunnel_ssh_commands() {
        let backend = SshRemoteBackend::new(SshTarget {
            host: "devbox.internal".to_string(),
            user: Some("deploy".to_string()),
            port: Some(2222),
            identity_file: Some("/home/dev/.ssh/id_ed25519".to_string()),
            remote_path: "/srv/projects/player-v2".to_string(),
        });

        let stdio_cmd = backend.stdio_host_command().expect("stdio cmd");
        assert_eq!(stdio_cmd.program, "ssh");
        let joined = stdio_cmd.to_command_line();
        assert!(joined.contains("ssh -o BatchMode=yes"));
        assert!(joined.contains("-p 2222"));
        assert!(joined.contains("-i /home/dev/.ssh/id_ed25519"));
        assert!(joined.contains("deploy@devbox.internal"));
        assert!(joined.contains("glcode host --stdio"));
        assert!(joined.contains("/srv/projects/player-v2"));

        let tunnel_cmd = backend
            .tunnel_command(&[SshPortForward {
                local_port: 15432,
                remote_host: "127.0.0.1".to_string(),
                remote_port: 5432,
            }])
            .expect("tunnel cmd");
        let tunnel_line = tunnel_cmd.to_command_line();
        assert!(tunnel_line.contains("ssh -N -o BatchMode=yes"));
        assert!(tunnel_line.contains("-o ExitOnForwardFailure=yes"));
        assert!(tunnel_line.contains("-L 15432:127.0.0.1:5432"));
    }

    #[test]
    fn translates_remote_ssh_uris_bidirectionally() {
        let simple = SshRemoteBackend::new(SshTarget {
            host: "build-01".to_string(),
            user: None,
            port: None,
            identity_file: None,
            remote_path: "/workspace/app".to_string(),
        });

        let uri = simple.to_remote_uri("/workspace/app/main.go").unwrap();
        assert_eq!(uri, "remote+ssh://build-01/workspace/app/main.go");
        assert_eq!(
            simple.from_remote_uri(&uri).unwrap(),
            "/workspace/app/main.go"
        );

        let with_auth = SshRemoteBackend::new(SshTarget {
            host: "prod.example".to_string(),
            user: Some("alice".to_string()),
            port: Some(2200),
            identity_file: None,
            remote_path: "/opt/app".to_string(),
        });
        let auth_uri = with_auth.to_remote_uri("/opt/app/go.mod").unwrap();
        assert_eq!(
            auth_uri,
            "remote+ssh://alice@prod.example:2200/opt/app/go.mod"
        );

        let (parsed, path) = parse_remote_uri(&auth_uri).unwrap();
        assert_eq!(parsed.user.as_deref(), Some("alice"));
        assert_eq!(parsed.host, "prod.example");
        assert_eq!(parsed.port, Some(2200));
        assert_eq!(path, "/opt/app/go.mod");
    }

    #[test]
    fn rejects_option_injection_in_host() {
        let bad = SshRemoteBackend::new(SshTarget {
            host: "-oProxyCommand=evil".to_string(),
            user: None,
            port: None,
            identity_file: None,
            remote_path: "/tmp".to_string(),
        });
        assert!(matches!(
            bad.stdio_host_command(),
            Err(SshError::InvalidHost(_))
        ));
    }
}
