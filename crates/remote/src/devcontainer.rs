use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned when locating or parsing `.devcontainer/devcontainer.json`.
#[derive(Debug, Error)]
pub enum DevContainerError {
    #[error("failed to read devcontainer configuration: {0}")]
    Io(#[from] std::io::Error),
    #[error("no .devcontainer/devcontainer.json found in workspace '{0}'")]
    NotFound(String),
    #[error("failed to parse devcontainer JSONC: {0}")]
    Json(#[from] serde_json::Error),
}

/// Build section (`"build": { "dockerfile": ..., "context": ..., "args": ... }`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevContainerBuild {
    #[serde(default, alias = "dockerFile")]
    pub dockerfile: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub args: BTreeMap<String, String>,
    #[serde(default)]
    pub target: Option<String>,
}

/// `"dockerComposeFile"` supports either a single string or a list of compose files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DockerComposeFile {
    Single(String),
    Multiple(Vec<String>),
}

impl DockerComposeFile {
    pub fn files(&self) -> Vec<&str> {
        match self {
            DockerComposeFile::Single(s) => vec![s.as_str()],
            DockerComposeFile::Multiple(v) => v.iter().map(String::as_str).collect(),
        }
    }
}

/// Entry inside `"forwardPorts"` (numeric port or `"service:port"` string).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ForwardPort {
    Port(u16),
    Spec(String),
}

/// Lifecycle command specification (`postCreateCommand`, etc.): string, argv array, or named map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LifecycleCommand {
    Shell(String),
    Args(Vec<String>),
    Parallel(BTreeMap<String, LifecycleCommand>),
}

/// High-level execution mode derived from a `devcontainer.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevContainerMode {
    Image,
    Dockerfile,
    DockerCompose,
    Unspecified,
}

/// Parsed `.devcontainer/devcontainer.json` specification.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevContainerConfig {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub build: Option<DevContainerBuild>,
    #[serde(default, alias = "dockerfile")]
    pub docker_file: Option<String>,
    #[serde(default)]
    pub docker_compose_file: Option<DockerComposeFile>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub workspace_folder: Option<String>,
    #[serde(default)]
    pub forward_ports: Vec<ForwardPort>,
    #[serde(default)]
    pub remote_env: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub post_create_command: Option<LifecycleCommand>,
    #[serde(default)]
    pub remote_user: Option<String>,
    #[serde(default)]
    pub features: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub customizations: BTreeMap<String, serde_json::Value>,
}

impl DevContainerConfig {
    /// Parse a JSONC string (allowing `//` comments, `/* */` comments, and trailing commas).
    pub fn parse_jsonc(src: &str) -> Result<Self, DevContainerError> {
        let without_comments = strip_jsonc_comments(src);
        let strict_json = strip_trailing_commas(&without_comments);
        Ok(serde_json::from_str(&strict_json)?)
    }

    /// Load and parse a specific `devcontainer.json` file path.
    pub fn from_file(path: &Path) -> Result<Self, DevContainerError> {
        let raw = fs::read_to_string(path)?;
        Self::parse_jsonc(&raw)
    }

    /// Discover and load `.devcontainer/devcontainer.json` (or `.devcontainer.json`) inside `workspace_root`.
    pub fn from_workspace(workspace_root: &Path) -> Result<Self, DevContainerError> {
        let primary = workspace_root
            .join(".devcontainer")
            .join("devcontainer.json");
        if primary.is_file() {
            return Self::from_file(&primary);
        }
        let fallback = workspace_root.join(".devcontainer.json");
        if fallback.is_file() {
            return Self::from_file(&fallback);
        }
        Err(DevContainerError::NotFound(
            workspace_root.display().to_string(),
        ))
    }

    /// Return the Dockerfile path declared either under `build.dockerfile` or legacy top-level `dockerFile`.
    pub fn effective_dockerfile(&self) -> Option<&str> {
        self.build
            .as_ref()
            .and_then(|b| b.dockerfile.as_deref())
            .or(self.docker_file.as_deref())
    }

    /// Classify how the dev container image/service should be provisioned.
    pub fn mode(&self) -> DevContainerMode {
        if self.docker_compose_file.is_some() {
            DevContainerMode::DockerCompose
        } else if self.effective_dockerfile().is_some() {
            DevContainerMode::Dockerfile
        } else if self.image.is_some() {
            DevContainerMode::Image
        } else {
            DevContainerMode::Unspecified
        }
    }
}

/// Strip `//` line comments and `/* ... */` block comments from JSONC while faithfully
/// preserving comment-like sequences inside JSON string literals (e.g. URLs like `https://...`).
pub fn strip_jsonc_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;

    while i < bytes.len() {
        if in_string {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            if ch == '\\' && i + 1 < bytes.len() {
                i += ch.len_utf8();
                let escaped = input[i..].chars().next().unwrap();
                out.push(escaped);
                i += escaped.len_utf8();
                continue;
            }
            if ch == '"' {
                in_string = false;
            }
            i += ch.len_utf8();
            continue;
        }

        if bytes[i] == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }

        // Line comment: // ... \n
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Block comment: /* ... */ (preserve newlines for clearer error line numbers)
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Remove JSONC trailing commas immediately preceding `}` or `]` outside string literals.
fn strip_trailing_commas(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;

    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }

        if c == ',' {
            let mut lookahead = i + 1;
            while lookahead < chars.len() && chars[lookahead].is_whitespace() {
                lookahead += 1;
            }
            if lookahead < chars.len() && matches!(chars[lookahead], '}' | ']') {
                // Skip trailing comma.
                i += 1;
                continue;
            }
        }

        out.push(c);
        i += 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_jsonc_devcontainer_with_comments_urls_and_trailing_commas() {
        let jsonc = r#"
// Full-stack GLCode Dev Container
{
    "name": "GLCode Go + PHP Dev",
    /* Base container image or Dockerfile build */
    "image": "ghcr.io/glcode/dev:1.0",
    "build": {
        "dockerfile": "Dockerfile.dev", // nested build config
        "context": "..",
        "args": {
            "GO_VERSION": "1.23",
        },
    },
    "dockerComposeFile": ["docker-compose.yml", "docker-compose.override.yml"],
    "service": "app",
    "workspaceFolder": "/workspaces/player-v2",
    "forwardPorts": [8080, "db:5432"],
    "remoteEnv": {
        "APP_URL": "https://dev.example.com/api/*not-a-comment*",
        "LOG_LEVEL": "debug",
    },
    "postCreateCommand": ["go", "mod", "download"],
    "remoteUser": "vscode",
    "features": {
        "ghcr.io/devcontainers/features/go:1": {
            "version": "1.23"
        },
    },
    "customizations": {
        "glcode": {
            "plugins": ["glcode.lang.go", "glcode.lang.php"],
        }
    }
}
"#;

        let cfg = DevContainerConfig::parse_jsonc(jsonc).expect("parse devcontainer jsonc");
        assert_eq!(cfg.name.as_deref(), Some("GLCode Go + PHP Dev"));
        assert_eq!(cfg.image.as_deref(), Some("ghcr.io/glcode/dev:1.0"));
        assert_eq!(cfg.effective_dockerfile(), Some("Dockerfile.dev"));
        assert_eq!(
            cfg.docker_compose_file.as_ref().unwrap().files(),
            vec!["docker-compose.yml", "docker-compose.override.yml"]
        );
        assert_eq!(cfg.service.as_deref(), Some("app"));
        assert_eq!(
            cfg.workspace_folder.as_deref(),
            Some("/workspaces/player-v2")
        );
        assert_eq!(
            cfg.forward_ports,
            vec![ForwardPort::Port(8080), ForwardPort::Spec("db:5432".into())]
        );
        assert_eq!(
            cfg.remote_env.get("APP_URL").and_then(|v| v.as_deref()),
            Some("https://dev.example.com/api/*not-a-comment*")
        );
        assert_eq!(
            cfg.post_create_command,
            Some(LifecycleCommand::Args(vec![
                "go".into(),
                "mod".into(),
                "download".into()
            ]))
        );
        assert_eq!(cfg.remote_user.as_deref(), Some("vscode"));
        assert!(cfg
            .features
            .contains_key("ghcr.io/devcontainers/features/go:1"));
        assert!(cfg.customizations.contains_key("glcode"));
        assert_eq!(cfg.mode(), DevContainerMode::DockerCompose);
    }

    #[test]
    fn strip_comments_preserves_escaped_quotes_and_urls() {
        let raw = r#"{"url": "https://example.com//a \"/*keep*/\"", /* drop */ "k": 1}"#;
        let cleaned = strip_jsonc_comments(raw);
        let parsed: serde_json::Value = serde_json::from_str(&cleaned).unwrap();
        assert_eq!(parsed["url"], "https://example.com//a \"/*keep*/\"");
        assert_eq!(parsed["k"], 1);
    }

    #[test]
    fn discovers_devcontainer_json_from_workspace_directory() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let ws = std::env::temp_dir().join(format!(
            "glcode-devcontainer-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(ws.join(".devcontainer")).unwrap();
        fs::write(
            ws.join(".devcontainer/devcontainer.json"),
            r#"// Workspace container
            { "name": "Rust Workspace", "image": "mcr.microsoft.com/devcontainers/rust:1" }"#,
        )
        .unwrap();

        let cfg = DevContainerConfig::from_workspace(&ws).expect("load from workspace");
        assert_eq!(cfg.name.as_deref(), Some("Rust Workspace"));
        assert_eq!(cfg.mode(), DevContainerMode::Image);

        let _ = fs::remove_dir_all(&ws);
    }
}
