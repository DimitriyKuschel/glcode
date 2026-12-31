//! Live GitLab REST API v4 and Asana REST API v1 clients, project/user
//! configuration store (tokens stored strictly in user-private `0o600` config
//! or `env:VAR` references, never plaintext in workspace files), and Git
//! remote auto-detection.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::gitlab::{MergeRequest, MrDiscussion, MrNote};

const HTTP_STATUS_MARKER: &str = "\n__GLCODE_HTTP_STATUS__:";

/// GitLab connection configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitLabSettings {
    pub base_url: String,
    pub project_path: String,
    /// Reference to token (e.g. `env:GITLAB_TOKEN`). Safe to store in project files.
    pub token_ref: String,
    /// Optional user-saved token stored ONLY in `~/.config/glcode/integrations.json` (`0o600`).
    #[serde(default)]
    pub token: String,
    /// `scheme://host[:port]` the user's token belongs to. The token is only ever sent to
    /// this origin, so a repository that points `base_url` elsewhere cannot receive it.
    #[serde(default)]
    pub token_origin: String,
}

impl Default for GitLabSettings {
    fn default() -> Self {
        Self {
            base_url: "https://gitlab.com".to_string(),
            project_path: String::new(),
            token_ref: "env:GITLAB_TOKEN".to_string(),
            token: String::new(),
            token_origin: String::new(),
        }
    }
}

impl GitLabSettings {
    /// The token to send to `base_url`, if any. `None` unless `base_url` is the origin the
    /// token was saved for and uses HTTPS (plain HTTP only to the local machine).
    pub fn resolved_token(&self) -> Option<String> {
        let origin = url_origin(&self.base_url)?;
        if !self.token_origin.is_empty() && !origin.eq_ignore_ascii_case(&self.token_origin) {
            return None;
        }
        if !is_secure_origin(&origin) {
            return None;
        }
        resolve_secret_token(&self.token_ref, &self.token)
    }

    /// `true` when a token is configured but withheld because `base_url` points to another
    /// origin (or to plain HTTP) than the one it was saved for.
    pub fn token_withheld(&self) -> bool {
        resolve_secret_token(&self.token_ref, &self.token).is_some()
            && self.resolved_token().is_none()
    }
}

/// `scheme://host[:port]` of an `http(s)` URL, lower-cased.
pub fn url_origin(url: &str) -> Option<String> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Drop userinfo (`user:pass@host`).
    let host = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{}", host.to_ascii_lowercase()))
}

fn is_secure_origin(origin: &str) -> bool {
    if origin.starts_with("https://") {
        return true;
    }
    let host = origin.trim_start_matches("http://");
    let host = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// Asana connection configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AsanaSettings {
    /// Reference to PAT (e.g. `env:ASANA_TOKEN`). Safe to store in project files.
    pub token_ref: String,
    /// Optional user-saved PAT stored ONLY in `~/.config/glcode/integrations.json` (`0o600`).
    #[serde(default)]
    pub token: String,
    pub workspace_gid: String,
    pub workspace_name: String,
    pub project_gid: String,
    pub project_name: String,
}

impl Default for AsanaSettings {
    fn default() -> Self {
        Self {
            token_ref: "env:ASANA_TOKEN".to_string(),
            token: String::new(),
            workspace_gid: String::new(),
            workspace_name: String::new(),
            project_gid: String::new(),
            project_name: String::new(),
        }
    }
}

impl AsanaSettings {
    pub fn resolved_token(&self) -> Option<String> {
        resolve_secret_token(&self.token_ref, &self.token)
    }
}

/// Combined GitLab + Asana settings for a workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntegrationsConfig {
    pub gitlab: GitLabSettings,
    pub asana: AsanaSettings,
}

/// Non-secret project-level projection saved in `<workspace>/.glcode/integrations.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct ProjectIntegrationsToml {
    gitlab_base_url: String,
    gitlab_project_path: String,
    gitlab_token_ref: String,
    asana_token_ref: String,
    asana_workspace_gid: String,
    asana_workspace_name: String,
    asana_project_gid: String,
    asana_project_name: String,
}

impl IntegrationsConfig {
    /// User-private config path (`~/.config/glcode/integrations.json`, mode `0o600`).
    pub fn user_config_path() -> Option<PathBuf> {
        glcode_common::paths::config_file("integrations.json")
    }

    pub fn project_config_path(workspace_root: &Path) -> PathBuf {
        workspace_root.join(".glcode/integrations.toml")
    }

    /// Loads merged config: user defaults/tokens -> project overrides -> git remote auto-detect.
    pub fn load(workspace_root: &Path) -> Self {
        let mut cfg = Self::default();

        if let Some(user_path) = Self::user_config_path() {
            if let Ok(raw) = fs::read_to_string(&user_path) {
                if let Ok(user_cfg) = serde_json::from_str::<IntegrationsConfig>(&raw) {
                    cfg = user_cfg;
                    // Legacy files stored per-project fields globally, which made every other
                    // workspace show the first project's MRs. Those come from the project file.
                    cfg.gitlab.project_path.clear();
                    cfg.asana.project_gid.clear();
                    cfg.asana.project_name.clear();
                    if cfg.gitlab.token_origin.is_empty() {
                        cfg.gitlab.token_origin =
                            url_origin(&cfg.gitlab.base_url).unwrap_or_default();
                    }
                }
            }
        }

        let proj_path = Self::project_config_path(workspace_root);
        if let Ok(raw) = fs::read_to_string(&proj_path) {
            if let Ok(p) = toml::from_str::<ProjectIntegrationsToml>(&raw) {
                if !p.gitlab_base_url.trim().is_empty() {
                    cfg.gitlab.base_url = p.gitlab_base_url;
                }
                if !p.gitlab_project_path.trim().is_empty() {
                    cfg.gitlab.project_path = p.gitlab_project_path;
                }
                // `*_token_ref` from a repository is ignored: a project must not choose which
                // secret (e.g. `env:AWS_SECRET_ACCESS_KEY`) the IDE sends to which host.
                if !p.asana_workspace_gid.trim().is_empty() {
                    cfg.asana.workspace_gid = p.asana_workspace_gid;
                }
                if !p.asana_workspace_name.trim().is_empty() {
                    cfg.asana.workspace_name = p.asana_workspace_name;
                }
                if !p.asana_project_gid.trim().is_empty() {
                    cfg.asana.project_gid = p.asana_project_gid;
                }
                if !p.asana_project_name.trim().is_empty() {
                    cfg.asana.project_name = p.asana_project_name;
                }
            }
        }

        if cfg.gitlab.project_path.trim().is_empty() {
            if let Some((base_url, project_path)) = detect_gitlab_from_workspace(workspace_root) {
                cfg.gitlab.base_url = base_url;
                cfg.gitlab.project_path = project_path;
            }
        }

        cfg
    }

    /// Saves tokens + defaults to user-private `0o600` JSON, and non-secret project
    /// settings to `<workspace>/.glcode/integrations.toml`.
    pub fn save(&self, workspace_root: &Path) -> Result<(), String> {
        if let Some(user_path) = Self::user_config_path() {
            // User file: secrets and personal defaults only. The token is bound to the origin
            // it is being saved for.
            let mut user = self.clone();
            user.gitlab.project_path.clear();
            user.asana.project_gid.clear();
            user.asana.project_name.clear();
            if resolve_secret_token(&user.gitlab.token_ref, &user.gitlab.token).is_some() {
                user.gitlab.token_origin = url_origin(&user.gitlab.base_url).unwrap_or_default();
            }
            let json = serde_json::to_string_pretty(&user)
                .map_err(|e| format!("serialize integrations config: {e}"))?;
            glcode_common::write_private(&user_path, json.as_bytes())
                .map_err(|e| format!("write user integrations: {e}"))?;
        }

        let proj_path = Self::project_config_path(workspace_root);
        if let Some(parent) = proj_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create .glcode dir: {e}"))?;
        }
        // Project file: no token references (they are personal and may hold a literal token).
        let proj = ProjectIntegrationsToml {
            gitlab_base_url: self.gitlab.base_url.clone(),
            gitlab_project_path: self.gitlab.project_path.clone(),
            gitlab_token_ref: String::new(),
            asana_token_ref: String::new(),
            asana_workspace_gid: self.asana.workspace_gid.clone(),
            asana_workspace_name: self.asana.workspace_name.clone(),
            asana_project_gid: self.asana.project_gid.clone(),
            asana_project_name: self.asana.project_name.clone(),
        };
        let toml_str =
            toml::to_string_pretty(&proj).map_err(|e| format!("serialize project toml: {e}"))?;
        glcode_common::atomic_write(&proj_path, toml_str.as_bytes())
            .map_err(|e| format!("write .glcode/integrations.toml: {e}"))
    }
}

/// Resolves a secret token from an explicit user-private value or `env:VAR_NAME`.
pub fn resolve_secret_token(token_ref: &str, user_token: &str) -> Option<String> {
    let direct = user_token.trim();
    if !direct.is_empty() {
        return Some(direct.to_string());
    }
    let tref = token_ref.trim();
    if let Some(var_name) = tref.strip_prefix("env:") {
        let var_name = var_name.trim();
        if var_name.is_empty() {
            return None;
        }
        return std::env::var(var_name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
    }
    if !tref.is_empty() {
        Some(tref.to_string())
    } else {
        None
    }
}

/// Detects `(base_url, project_path)` from a Git remote URL (SSH, scp-like, or HTTP(S)).
///
/// Examples:
/// - `git@gitlab.com:group/sub/repo.git` -> `("https://gitlab.com", "group/sub/repo")`
/// - `ssh://git@gitlab.etech.pw:2222/team/app.git` -> `("https://gitlab.etech.pw", "team/app")`
/// - `https://gitlab.etech.pw/team/app.git` -> `("https://gitlab.etech.pw", "team/app")`
pub fn detect_gitlab_from_remote_url(raw_url: &str) -> Option<(String, String)> {
    let url = raw_url.trim();
    if url.is_empty() {
        return None;
    }

    if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    {
        let scheme = if url.starts_with("http://") {
            "http"
        } else {
            "https"
        };
        let (host_part, path_part) = rest.split_once('/')?;
        let host = host_part
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(host_part);
        let project_path = path_part.trim_matches('/').trim_end_matches(".git");
        if host.is_empty() || project_path.is_empty() || !project_path.contains('/') {
            return None;
        }
        return Some((format!("{scheme}://{host}"), project_path.to_string()));
    }

    if let Some(rest) = url.strip_prefix("ssh://") {
        let (host_part, path_part) = rest.split_once('/')?;
        let host_with_port = host_part
            .rsplit_once('@')
            .map(|(_, h)| h)
            .unwrap_or(host_part);
        let host = host_with_port
            .split_once(':')
            .map(|(h, _)| h)
            .unwrap_or(host_with_port);
        let project_path = path_part.trim_matches('/').trim_end_matches(".git");
        if host.is_empty() || project_path.is_empty() || !project_path.contains('/') {
            return None;
        }
        return Some((format!("https://{host}"), project_path.to_string()));
    }

    // scp-like syntax: `git@host:group/project.git`
    if let Some((user_host, path_part)) = url.split_once(':') {
        if !user_host.contains('/') {
            let host = user_host
                .rsplit_once('@')
                .map(|(_, h)| h)
                .unwrap_or(user_host);
            let project_path = path_part.trim_matches('/').trim_end_matches(".git");
            if !host.is_empty() && !project_path.is_empty() && project_path.contains('/') {
                return Some((format!("https://{host}"), project_path.to_string()));
            }
        }
    }

    None
}

/// Inspects `git remote get-url origin` inside `workspace_root` to detect GitLab URL & path.
pub fn detect_gitlab_from_workspace(workspace_root: &Path) -> Option<(String, String)> {
    let out = Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let url = String::from_utf8_lossy(&out.stdout);
    detect_gitlab_from_remote_url(url.trim())
}

/// Generates a clean Git branch slug from a task/issue prefix, optional ID, and title.
pub fn branch_name_from_task(prefix: &str, id: Option<&str>, title: &str) -> String {
    let clean_prefix = prefix.trim().trim_matches('/');
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "task" } else { slug };

    let tail = match id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw_id) => {
            let short_id: String = raw_id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .take(16)
                .collect();
            if short_id.is_empty() {
                slug.to_string()
            } else {
                format!("{short_id}-{slug}")
            }
        }
        None => slug.to_string(),
    };

    if clean_prefix.is_empty() {
        tail
    } else {
        format!("{clean_prefix}/{tail}")
    }
}

/// Percent-encodes a GitLab project path (`group/sub/repo` -> `group%2Fsub%2Frepo`).
pub fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// Escapes a value for a double-quoted entry in a `curl --config -` stdin stream.
pub fn escape_curl_config_value(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 8);
    for ch in val.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

/// Performs an HTTPS request via system `curl --config -` (passing URL, headers,
/// and payload strictly over stdin so auth tokens never appear in process argv).
pub fn curl_http_request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    json_body: Option<&str>,
) -> Result<(u16, String), String> {
    let mut cfg = String::new();
    cfg.push_str("silent\n");
    cfg.push_str("show-error\n");
    // No `location`: a redirect would forward the PRIVATE-TOKEN header to another host.
    cfg.push_str("max-time = 15\n");
    cfg.push_str(&format!(
        "request = \"{}\"\n",
        escape_curl_config_value(method)
    ));
    cfg.push_str(&format!("url = \"{}\"\n", escape_curl_config_value(url)));
    cfg.push_str("header = \"Accept: application/json\"\n");
    for (k, v) in headers {
        let header_line = format!("{k}: {v}");
        cfg.push_str(&format!(
            "header = \"{}\"\n",
            escape_curl_config_value(&header_line)
        ));
    }
    if let Some(body) = json_body {
        cfg.push_str("header = \"Content-Type: application/json\"\n");
        cfg.push_str(&format!(
            "data-raw = \"{}\"\n",
            escape_curl_config_value(body)
        ));
    }
    cfg.push_str(&format!(
        "write-out = \"{}\"\n",
        escape_curl_config_value(&format!("{HTTP_STATUS_MARKER}%{{http_code}}"))
    ));

    let mut child = Command::new("curl")
        .args(["--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to launch curl: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(cfg.as_bytes())
            .map_err(|e| format!("failed to pass request to curl: {e}"))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("curl wait error: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("curl exited with status {}", output.status)
        } else {
            err
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if let Some(pos) = stdout.rfind(HTTP_STATUS_MARKER) {
        let body = stdout[..pos].to_string();
        let code_str = stdout[pos + HTTP_STATUS_MARKER.len()..].trim();
        let status = code_str.parse::<u16>().unwrap_or(0);
        Ok((status, body))
    } else {
        Ok((200, stdout))
    }
}

fn ensure_http_ok(status: u16, body: String, service: &str) -> Result<String, String> {
    if (200..300).contains(&status) {
        return Ok(body);
    }
    let snippet = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| {
            v.get("message")
                .or_else(|| v.get("error"))
                .and_then(|m| m.as_str().map(String::from).or_else(|| Some(m.to_string())))
                .or_else(|| {
                    v.get("errors")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(|e| e.get("message"))
                        .and_then(Value::as_str)
                        .map(String::from)
                })
        })
        .unwrap_or_else(|| body.chars().take(240).collect());
    Err(format!("{service} HTTP {status}: {snippet}"))
}

// ============================================================================
// GitLab REST API v4 Client
// ============================================================================

/// GitLab Merge Request diff SHAs required to anchor inline review discussions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLabMrDiffRefs {
    pub base_sha: String,
    pub start_sha: String,
    pub head_sha: String,
}

/// Single changed file diff returned by `GET /merge_requests/:iid/changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLabMrDiffFile {
    pub old_path: String,
    pub new_path: String,
    pub diff: String,
    pub new_file: bool,
    pub deleted_file: bool,
    pub renamed_file: bool,
}

/// Structured code review finding generated by an AI agent and ready to publish to GitLab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReviewComment {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default = "default_review_severity")]
    pub severity: String,
    pub body: String,
    #[serde(default)]
    pub suggestion: Option<String>,
}

fn default_review_severity() -> String {
    "suggestion".to_string()
}

/// Complete AI code review output (overall summary + list of file/line comments).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiReviewReport {
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub comments: Vec<AiReviewComment>,
}

/// Outcome summary when publishing AI review comments to GitLab.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishReviewResult {
    pub summary_posted: bool,
    pub inline_posted: usize,
    pub fallback_notes_posted: usize,
    pub errors: Vec<String>,
}

/// Merge Request record returned by GitLab REST API v4 (wraps [`MergeRequest`] + web URL).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitLabMrRecord {
    pub mr: MergeRequest,
    pub web_url: String,
    pub updated_at: String,
    pub labels: Vec<String>,
}

/// GitLab CI/CD Pipeline summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLabPipeline {
    pub id: u64,
    pub iid: u64,
    pub status: String,
    pub ref_name: String,
    pub sha: String,
    pub web_url: String,
    pub created_at: String,
    pub source: String,
}

/// GitLab CI/CD Job inside a pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GitLabJob {
    pub id: u64,
    pub name: String,
    pub stage: String,
    pub status: String,
    pub duration_secs: Option<f64>,
    pub web_url: String,
    pub allow_failure: bool,
}

/// GitLab Issue summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLabIssue {
    pub iid: u64,
    pub title: String,
    pub description: String,
    pub state: String,
    pub author: String,
    pub assignees: Vec<String>,
    pub labels: Vec<String>,
    pub web_url: String,
    pub updated_at: String,
}

/// Live GitLab REST API v4 client.
#[derive(Debug, Clone)]
pub struct GitLabClient {
    pub base_url: String,
    pub project_path: String,
    token: Option<String>,
}

impl GitLabClient {
    pub fn from_settings(settings: &GitLabSettings) -> Self {
        Self {
            base_url: settings.base_url.trim().trim_end_matches('/').to_string(),
            project_path: settings.project_path.trim().trim_matches('/').to_string(),
            token: settings.resolved_token(),
        }
    }

    pub fn has_token(&self) -> bool {
        self.token.as_ref().is_some_and(|t| !t.is_empty())
    }

    fn project_api_prefix(&self) -> Result<String, String> {
        if self.base_url.is_empty() {
            return Err("GitLab URL is not configured".into());
        }
        if self.project_path.is_empty() {
            return Err("GitLab project path (e.g. group/repo) is not configured".into());
        }
        let encoded = url_encode_component(&self.project_path);
        Ok(format!("{}/api/v4/projects/{encoded}", self.base_url))
    }

    fn request(&self, method: &str, url: &str, json_body: Option<&str>) -> Result<String, String> {
        let mut headers: Vec<(&str, &str)> = Vec::new();
        if let Some(ref tok) = self.token {
            headers.push(("PRIVATE-TOKEN", tok.as_str()));
        }
        let (status, body) = curl_http_request(method, url, &headers, json_body)?;
        ensure_http_ok(status, body, "GitLab")
    }

    /// Verifies credentials via `GET /api/v4/user` (or project metadata if public/unauthenticated).
    pub fn test_connection(&self) -> Result<String, String> {
        if self.base_url.is_empty() {
            return Err("GitLab URL is empty".into());
        }
        if self.has_token() {
            let url = format!("{}/api/v4/user", self.base_url);
            let body = self.request("GET", &url, None)?;
            let val: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
            let user = val
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or("user");
            let name = val.get("name").and_then(Value::as_str).unwrap_or("");
            if name.is_empty() {
                Ok(format!("@{user}"))
            } else {
                Ok(format!("{name} (@{user})"))
            }
        } else {
            let prefix = self.project_api_prefix()?;
            let body = self.request("GET", &prefix, None)?;
            let val: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
            let path = val
                .get("path_with_namespace")
                .and_then(Value::as_str)
                .unwrap_or(&self.project_path);
            Ok(format!("Public: {path}"))
        }
    }

    /// Lists merge requests (`state`: `opened`|`merged`|`closed`|`all`, `scope`: `all`|`assigned_to_me`|`created_by_me`).
    pub fn list_merge_requests(
        &self,
        state: &str,
        scope: &str,
    ) -> Result<Vec<GitLabMrRecord>, String> {
        let prefix = self.project_api_prefix()?;
        let url = format!(
            "{prefix}/merge_requests?state={state}&scope={scope}&order_by=updated_at&sort=desc&per_page=30"
        );
        let body = self.request("GET", &url, None)?;
        parse_gitlab_mrs_json(&body)
    }

    /// Loads discussions and inline notes/suggestions for a merge request.
    pub fn get_mr_discussions(&self, iid: u64) -> Result<Vec<MrDiscussion>, String> {
        let prefix = self.project_api_prefix()?;
        let url = format!("{prefix}/merge_requests/{iid}/discussions?per_page=60");
        let body = self.request("GET", &url, None)?;
        parse_gitlab_discussions_json(&body)
    }

    /// Posts a new top-level comment on a merge request.
    pub fn post_mr_note(&self, iid: u64, body_text: &str) -> Result<(), String> {
        let prefix = self.project_api_prefix()?;
        let url = format!("{prefix}/merge_requests/{iid}/notes");
        let payload = serde_json::json!({ "body": body_text }).to_string();
        self.request("POST", &url, Some(&payload))?;
        Ok(())
    }

    /// Fetches `diff_refs` (`base_sha`/`start_sha`/`head_sha`) and changed file diffs for an MR.
    pub fn get_mr_changes(
        &self,
        iid: u64,
    ) -> Result<(GitLabMrDiffRefs, Vec<GitLabMrDiffFile>), String> {
        let prefix = self.project_api_prefix()?;
        let url = format!("{prefix}/merge_requests/{iid}/changes");
        let body = self.request("GET", &url, None)?;
        parse_gitlab_mr_changes_json(&body)
    }

    /// Lists merge requests associated with a specific commit SHA.
    pub fn find_mrs_for_commit(&self, sha: &str) -> Result<Vec<GitLabMrRecord>, String> {
        let prefix = self.project_api_prefix()?;
        let s = url_encode_component(sha);
        let url = format!("{prefix}/repository/commits/{s}/merge_requests");
        let body = self.request("GET", &url, None)?;
        parse_gitlab_mrs_json(&body)
    }

    /// Posts an inline diff discussion on a Merge Request. Returns `Ok(true)` if anchored
    /// inline on the exact line, or falls back to an MR note mentioning `path:line` (`Ok(false)`)
    /// when GitLab rejects the diff position (e.g. unchanged context line).
    pub fn post_mr_inline_comment(
        &self,
        iid: u64,
        refs: &GitLabMrDiffRefs,
        old_path: &str,
        new_path: &str,
        new_line: u32,
        body_text: &str,
    ) -> Result<bool, String> {
        if !refs.base_sha.is_empty() && !refs.head_sha.is_empty() && !new_path.is_empty() {
            let prefix = self.project_api_prefix()?;
            let url = format!("{prefix}/merge_requests/{iid}/discussions");
            let payload = serde_json::json!({
                "body": body_text,
                "position": {
                    "position_type": "text",
                    "base_sha": refs.base_sha,
                    "start_sha": if refs.start_sha.is_empty() { &refs.base_sha } else { &refs.start_sha },
                    "head_sha": refs.head_sha,
                    "old_path": if old_path.is_empty() { new_path } else { old_path },
                    "new_path": new_path,
                    "new_line": new_line
                }
            })
            .to_string();
            if self.request("POST", &url, Some(&payload)).is_ok() {
                return Ok(true);
            }
        }

        let fallback = if new_path.is_empty() {
            body_text.to_string()
        } else {
            format!("**`{new_path}:{new_line}`**\n\n{body_text}")
        };
        self.post_mr_note(iid, &fallback)?;
        Ok(false)
    }

    /// Posts a comment on a specific GitLab commit (anchored inline when `path` + `line` are valid,
    /// with automatic fallback to a commit-level comment if the line isn't in the commit diff).
    pub fn post_commit_comment(
        &self,
        sha: &str,
        path: Option<&str>,
        line: Option<u32>,
        body_text: &str,
    ) -> Result<bool, String> {
        let prefix = self.project_api_prefix()?;
        let s = url_encode_component(sha);
        let url = format!("{prefix}/repository/commits/{s}/comments");

        if let (Some(p), Some(ln)) = (path.filter(|p| !p.trim().is_empty()), line) {
            let payload = serde_json::json!({
                "note": body_text,
                "path": p,
                "line": ln,
                "line_type": "new"
            })
            .to_string();
            if self.request("POST", &url, Some(&payload)).is_ok() {
                return Ok(true);
            }
            let fallback = serde_json::json!({
                "note": format!("**`{p}:{ln}`**\n\n{body_text}")
            })
            .to_string();
            self.request("POST", &url, Some(&fallback))?;
            return Ok(false);
        }

        let payload = serde_json::json!({ "note": body_text }).to_string();
        self.request("POST", &url, Some(&payload))?;
        Ok(false)
    }

    /// Publishes an AI review summary and selected comments to a GitLab Merge Request.
    pub fn publish_ai_review_to_mr(
        &self,
        iid: u64,
        refs: Option<&GitLabMrDiffRefs>,
        summary: Option<&str>,
        comments: &[AiReviewComment],
    ) -> PublishReviewResult {
        let mut res = PublishReviewResult::default();

        let fetched_refs = if refs.is_some() {
            None
        } else {
            self.get_mr_changes(iid).ok().map(|(r, _)| r)
        };
        let eff_refs = refs.or(fetched_refs.as_ref());

        if let Some(sum) = summary.map(str::trim).filter(|s| !s.is_empty()) {
            let body = format!("### AI Code Review Summary\n\n{sum}");
            match self.post_mr_note(iid, &body) {
                Ok(()) => res.summary_posted = true,
                Err(e) => res.errors.push(format!("Summary note: {e}")),
            }
        }

        for c in comments {
            let formatted = format_gitlab_review_comment(c);
            let post_res = match (eff_refs, c.line) {
                (Some(r), Some(ln)) if !c.path.trim().is_empty() && ln > 0 => {
                    self.post_mr_inline_comment(iid, r, &c.path, &c.path, ln, &formatted)
                }
                _ => {
                    let note = if c.path.trim().is_empty() {
                        formatted
                    } else if let Some(ln) = c.line {
                        format!("**`{}:{ln}`**\n\n{formatted}", c.path)
                    } else {
                        format!("**`{}`**\n\n{formatted}", c.path)
                    };
                    self.post_mr_note(iid, &note).map(|()| false)
                }
            };
            match post_res {
                Ok(true) => res.inline_posted += 1,
                Ok(false) => res.fallback_notes_posted += 1,
                Err(e) => res.errors.push(format!("{}: {e}", c.path)),
            }
        }
        res
    }

    /// Publishes an AI review summary and selected comments to a specific GitLab commit.
    pub fn publish_ai_review_to_commit(
        &self,
        sha: &str,
        summary: Option<&str>,
        comments: &[AiReviewComment],
    ) -> PublishReviewResult {
        let mut res = PublishReviewResult::default();

        if let Some(sum) = summary.map(str::trim).filter(|s| !s.is_empty()) {
            let body = format!("### AI Code Review Summary\n\n{sum}");
            match self.post_commit_comment(sha, None, None, &body) {
                Ok(_) => res.summary_posted = true,
                Err(e) => res.errors.push(format!("Summary comment: {e}")),
            }
        }

        for c in comments {
            let formatted = format_gitlab_review_comment(c);
            let p = if c.path.trim().is_empty() {
                None
            } else {
                Some(c.path.as_str())
            };
            match self.post_commit_comment(sha, p, c.line, &formatted) {
                Ok(true) => res.inline_posted += 1,
                Ok(false) => res.fallback_notes_posted += 1,
                Err(e) => res.errors.push(format!("{}: {e}", c.path)),
            }
        }
        res
    }

    /// Lists recent CI/CD pipelines.
    pub fn list_pipelines(&self) -> Result<Vec<GitLabPipeline>, String> {
        let prefix = self.project_api_prefix()?;
        let url = format!("{prefix}/pipelines?per_page=20");
        let body = self.request("GET", &url, None)?;
        parse_gitlab_pipelines_json(&body)
    }

    /// Lists jobs belonging to a pipeline.
    pub fn list_pipeline_jobs(&self, pipeline_id: u64) -> Result<Vec<GitLabJob>, String> {
        let prefix = self.project_api_prefix()?;
        let url = format!("{prefix}/pipelines/{pipeline_id}/jobs?per_page=60");
        let body = self.request("GET", &url, None)?;
        parse_gitlab_jobs_json(&body)
    }

    /// Fetches the raw job log trace (`GET /jobs/:id/trace`).
    pub fn get_job_trace(&self, job_id: u64) -> Result<String, String> {
        let prefix = self.project_api_prefix()?;
        let url = format!("{prefix}/jobs/{job_id}/trace");
        self.request("GET", &url, None)
    }

    /// Retries a CI/CD job.
    pub fn retry_job(&self, job_id: u64) -> Result<GitLabJob, String> {
        let prefix = self.project_api_prefix()?;
        let url = format!("{prefix}/jobs/{job_id}/retry");
        let body = self.request("POST", &url, None)?;
        parse_gitlab_single_job_json(&body)
    }

    /// Cancels a running/pending CI/CD job.
    pub fn cancel_job(&self, job_id: u64) -> Result<GitLabJob, String> {
        let prefix = self.project_api_prefix()?;
        let url = format!("{prefix}/jobs/{job_id}/cancel");
        let body = self.request("POST", &url, None)?;
        parse_gitlab_single_job_json(&body)
    }

    /// Plays a manual CI/CD job.
    pub fn play_job(&self, job_id: u64) -> Result<GitLabJob, String> {
        let prefix = self.project_api_prefix()?;
        let url = format!("{prefix}/jobs/{job_id}/play");
        let body = self.request("POST", &url, None)?;
        parse_gitlab_single_job_json(&body)
    }

    /// Lists project issues (`state`: `opened`|`closed`|`all`).
    pub fn list_issues(&self, state: &str) -> Result<Vec<GitLabIssue>, String> {
        let prefix = self.project_api_prefix()?;
        let url =
            format!("{prefix}/issues?state={state}&order_by=updated_at&sort=desc&per_page=30");
        let body = self.request("GET", &url, None)?;
        parse_gitlab_issues_json(&body)
    }
}

pub fn parse_gitlab_mr_changes_json(
    body: &str,
) -> Result<(GitLabMrDiffRefs, Vec<GitLabMrDiffFile>), String> {
    let val: Value = serde_json::from_str(body).map_err(|e| format!("parse MR changes: {e}"))?;
    let dr = val.get("diff_refs");
    let refs = GitLabMrDiffRefs {
        base_sha: dr
            .and_then(|d| d.get("base_sha"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        start_sha: dr
            .and_then(|d| d.get("start_sha"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        head_sha: dr
            .and_then(|d| d.get("head_sha"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    };
    let changes = val
        .get("changes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let files = changes
        .iter()
        .map(|c| GitLabMrDiffFile {
            old_path: c
                .get("old_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            new_path: c
                .get("new_path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            diff: c
                .get("diff")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            new_file: c.get("new_file").and_then(Value::as_bool).unwrap_or(false),
            deleted_file: c
                .get("deleted_file")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            renamed_file: c
                .get("renamed_file")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
        .collect();
    Ok((refs, files))
}

/// Formats a single [`AiReviewComment`] as clean GitLab Markdown, including a 1-click
/// GitLab `suggestion` block if replacement code was proposed.
pub fn format_gitlab_review_comment(comment: &AiReviewComment) -> String {
    let sev = comment.severity.trim().to_ascii_uppercase();
    let badge = match sev.as_str() {
        "CRITICAL" | "ERROR" | "BUG" => "**[CRITICAL]**",
        "WARNING" | "WARN" => "**[WARNING]**",
        "NIT" | "INFO" => "**[NIT]**",
        _ => "**[SUGGESTION]**",
    };
    let mut out = format!("{badge} {}", comment.body.trim());
    if let Some(ref sug) = comment.suggestion {
        if !sug.trim().is_empty() {
            out.push_str("\n\n```suggestion:-0+0\n");
            out.push_str(sug.trim_end_matches('\n'));
            out.push_str("\n```");
        }
    }
    out
}

/// Parses an AI agent's review response into an [`AiReviewReport`].
///
/// Accepts raw JSON, JSON inside ```` ```json ... ``` ```` code fences, or a JSON object
/// embedded inside prose. Falls back gracefully to a summary-only report if the agent
/// replied with plain Markdown.
pub fn parse_ai_review_report(raw: &str) -> AiReviewReport {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return AiReviewReport::default();
    }

    // 1. Direct JSON parse.
    if let Ok(rep) = serde_json::from_str::<AiReviewReport>(trimmed) {
        if !rep.summary.is_empty() || !rep.comments.is_empty() {
            return rep;
        }
    }

    // 2. Search fenced ```json ... ``` or ``` ... ``` blocks.
    let mut rest = trimmed;
    while let Some(start) = rest.find("```") {
        let after_fence = &rest[start + 3..];
        let nl = after_fence.find('\n').unwrap_or(after_fence.len());
        let body_start = &after_fence[nl..].trim_start_matches(['\r', '\n']);
        if let Some(end) = body_start.find("```") {
            let block = body_start[..end].trim();
            if let Ok(rep) = serde_json::from_str::<AiReviewReport>(block) {
                if !rep.summary.is_empty() || !rep.comments.is_empty() {
                    return rep;
                }
            }
            rest = &body_start[end + 3..];
        } else {
            break;
        }
    }

    // 3. Scan for the outermost `{ ... }` JSON object containing `"comments"` or `"summary"`.
    if let (Some(first_brace), Some(last_brace)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if first_brace < last_brace {
            let candidate = &trimmed[first_brace..=last_brace];
            if let Ok(rep) = serde_json::from_str::<AiReviewReport>(candidate) {
                if !rep.summary.is_empty() || !rep.comments.is_empty() {
                    return rep;
                }
            }
        }
    }

    // 4. Plain Markdown fallback so the user always receives publishable review feedback.
    AiReviewReport {
        summary: trimmed.to_string(),
        comments: Vec::new(),
    }
}

/// Asks an agent to fix `comments` that a code review of `target_label` found: one numbered
/// item per finding with its location, severity, explanation and suggested change.
pub fn build_review_fix_prompt(target_label: &str, comments: &[AiReviewComment]) -> String {
    let mut prompt = format!(
        "Fix these findings from a code review of {target_label}. Work in the current \
         checkout; if it does not contain the reviewed change, say so and stop. Make the \
         smallest change that resolves each finding and leave unrelated code alone. If a \
         finding is wrong, keep the code and say why. Finish with what you did for each \
         finding, by number.\n"
    );
    let indented = |prompt: &mut String, text: &str| {
        for line in text.lines() {
            prompt.push_str("   ");
            prompt.push_str(line);
            prompt.push('\n');
        }
    };
    for (i, c) in comments.iter().enumerate() {
        let location = match (c.path.is_empty(), c.line) {
            (false, Some(line)) => format!("{}:{line}", c.path),
            (false, None) => c.path.clone(),
            (true, _) => "general".into(),
        };
        prompt.push_str(&format!("\n{}. [{}] {location}\n", i + 1, c.severity));
        indented(&mut prompt, c.body.trim());
        // Only surrounding line breaks go: the first line's indentation is code.
        let suggestion = c
            .suggestion
            .as_deref()
            .map(|s| s.trim_matches(['\r', '\n']));
        if let Some(s) = suggestion.filter(|s| !s.trim().is_empty()) {
            // A fence longer than any run of backticks in the suggestion.
            let longest = s.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
            let fence = "`".repeat(longest.max(2) + 1);
            prompt.push_str(&format!("   Suggested change:\n   {fence}\n"));
            indented(&mut prompt, s);
            prompt.push_str(&format!("   {fence}\n"));
        }
    }
    prompt
}

/// Constructs a structured code-review prompt for any CLI AI agent (`agy`, `claude`, `codex`).
pub fn build_ai_review_prompt(
    target_label: &str,
    diff_text: &str,
    diff_file_hint: Option<&str>,
    extra_instructions: &str,
    output_json_path: Option<&str>,
) -> String {
    const MAX_INLINE_DIFF_BYTES: usize = 24 * 1024;
    let mut prompt = String::new();
    prompt.push_str(&format!(
        "Perform a thorough, high-signal code review of {target_label}.\n"
    ));
    prompt.push_str(
        "Focus on real bugs, security vulnerabilities, race conditions, error-handling gaps, edge cases, and maintainability. Avoid trivial formatting nitpicks.\n",
    );
    if !extra_instructions.trim().is_empty() {
        prompt.push_str("\nAdditional review focus:\n");
        prompt.push_str(extra_instructions.trim());
        prompt.push('\n');
    }
    prompt.push_str("\nReturn your review STRICTLY as a JSON object matching this schema");
    if let Some(out_path) = output_json_path {
        prompt.push_str(&format!(
            " (and also save the exact JSON to `{out_path}` if writing files is available)"
        ));
    }
    prompt.push_str(
        ":\n```json\n{\n  \"summary\": \"Concise overall assessment of the changes\",\n  \"comments\": [\n    {\n      \"path\": \"relative/file/path.ext\",\n      \"line\": 42,\n      \"severity\": \"critical | warning | suggestion | nit\",\n      \"body\": \"Clear explanation of the issue and why it matters\",\n      \"suggestion\": \"optional exact replacement code for that line (or null)\"\n    }\n  ]\n}\n```\n",
    );
    prompt.push_str(
        "Use 1-based line numbers from the NEW version of each file shown in the diff (`+` / context lines). If there are no issues, return an empty `comments` array and say LGTM in `summary`.\n",
    );

    if diff_text.len() <= MAX_INLINE_DIFF_BYTES {
        prompt.push_str("\nDiff to review:\n```diff\n");
        prompt.push_str(diff_text);
        if !diff_text.ends_with('\n') {
            prompt.push('\n');
        }
        prompt.push_str("```\n");
    } else if let Some(path) = diff_file_hint {
        prompt.push_str(&format!(
            "\nThe diff is large ({} bytes) and has been saved to `{path}`. Read that file and review all changed hunks.\n",
            diff_text.len()
        ));
    } else {
        let mut cut = MAX_INLINE_DIFF_BYTES;
        while cut > 0 && !diff_text.is_char_boundary(cut) {
            cut -= 1;
        }
        prompt.push_str("\nDiff to review (truncated):\n```diff\n");
        prompt.push_str(&diff_text[..cut]);
        prompt.push_str("\n... [truncated]\n```\n");
    }

    prompt
}

pub fn parse_gitlab_mrs_json(body: &str) -> Result<Vec<GitLabMrRecord>, String> {
    let arr: Vec<Value> = serde_json::from_str(body).map_err(|e| format!("parse MRs: {e}"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let iid = item.get("iid").and_then(Value::as_u64).unwrap_or(0);
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let author = item
            .get("author")
            .and_then(|a| a.get("username").or_else(|| a.get("name")))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let source_branch = item
            .get("source_branch")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let target_branch = item
            .get("target_branch")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let state = item
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("opened")
            .to_string();
        let draft = item
            .get("draft")
            .or_else(|| item.get("work_in_progress"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let pipeline_status = item
            .get("head_pipeline")
            .and_then(|p| p.get("status"))
            .and_then(Value::as_str)
            .or_else(|| item.get("detailed_merge_status").and_then(Value::as_str))
            .map(String::from);
        let web_url = item
            .get("web_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let updated_at = item
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let labels = item
            .get("labels")
            .and_then(Value::as_array)
            .map(|ls| {
                ls.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();

        out.push(GitLabMrRecord {
            mr: MergeRequest {
                iid,
                title,
                description,
                author,
                source_branch,
                target_branch,
                state,
                draft,
                pipeline_status,
                discussions: Vec::new(),
                reviewed_files: Vec::new(),
            },
            web_url,
            updated_at,
            labels,
        });
    }
    Ok(out)
}

pub fn parse_gitlab_discussions_json(body: &str) -> Result<Vec<MrDiscussion>, String> {
    let arr: Vec<Value> =
        serde_json::from_str(body).map_err(|e| format!("parse MR discussions: {e}"))?;
    let mut out = Vec::new();
    for item in arr {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let raw_notes = item
            .get("notes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut rel_path: Option<String> = None;
        let mut line: Option<u32> = None;
        let mut resolved = false;
        let mut notes = Vec::new();

        for n in raw_notes {
            if n.get("system").and_then(Value::as_bool).unwrap_or(false) {
                continue;
            }
            if rel_path.is_none() {
                if let Some(pos) = n.get("position") {
                    rel_path = pos
                        .get("new_path")
                        .or_else(|| pos.get("old_path"))
                        .and_then(Value::as_str)
                        .map(String::from);
                    line = pos
                        .get("new_line")
                        .or_else(|| pos.get("old_line"))
                        .and_then(Value::as_u64)
                        .map(|v| v as u32);
                }
            }
            if n.get("resolved").and_then(Value::as_bool).unwrap_or(false) {
                resolved = true;
            }
            notes.push(MrNote {
                id: n.get("id").and_then(Value::as_u64).unwrap_or(0),
                author: n
                    .get("author")
                    .and_then(|a| a.get("username").or_else(|| a.get("name")))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                body: n
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                created_at: n
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }

        if !notes.is_empty() {
            out.push(MrDiscussion {
                id,
                rel_path,
                line,
                resolved,
                notes,
            });
        }
    }
    Ok(out)
}

pub fn parse_gitlab_pipelines_json(body: &str) -> Result<Vec<GitLabPipeline>, String> {
    let arr: Vec<Value> =
        serde_json::from_str(body).map_err(|e| format!("parse pipelines: {e}"))?;
    Ok(arr
        .into_iter()
        .map(|item| GitLabPipeline {
            id: item.get("id").and_then(Value::as_u64).unwrap_or(0),
            iid: item.get("iid").and_then(Value::as_u64).unwrap_or(0),
            status: item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            ref_name: item
                .get("ref")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            sha: item
                .get("sha")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(8)
                .collect(),
            web_url: item
                .get("web_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            created_at: item
                .get("created_at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            source: item
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect())
}

fn job_from_value(item: &Value) -> GitLabJob {
    GitLabJob {
        id: item.get("id").and_then(Value::as_u64).unwrap_or(0),
        name: item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        stage: item
            .get("stage")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        status: item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        duration_secs: item.get("duration").and_then(Value::as_f64),
        web_url: item
            .get("web_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        allow_failure: item
            .get("allow_failure")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

pub fn parse_gitlab_jobs_json(body: &str) -> Result<Vec<GitLabJob>, String> {
    let arr: Vec<Value> = serde_json::from_str(body).map_err(|e| format!("parse jobs: {e}"))?;
    Ok(arr.iter().map(job_from_value).collect())
}

pub fn parse_gitlab_single_job_json(body: &str) -> Result<GitLabJob, String> {
    let item: Value = serde_json::from_str(body).map_err(|e| format!("parse job: {e}"))?;
    Ok(job_from_value(&item))
}

pub fn parse_gitlab_issues_json(body: &str) -> Result<Vec<GitLabIssue>, String> {
    let arr: Vec<Value> = serde_json::from_str(body).map_err(|e| format!("parse issues: {e}"))?;
    Ok(arr
        .into_iter()
        .map(|item| GitLabIssue {
            iid: item.get("iid").and_then(Value::as_u64).unwrap_or(0),
            title: item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            description: item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            state: item
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("opened")
                .to_string(),
            author: item
                .get("author")
                .and_then(|a| a.get("username").or_else(|| a.get("name")))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            assignees: item
                .get("assignees")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|u| {
                            u.get("username")
                                .or_else(|| u.get("name"))
                                .and_then(Value::as_str)
                                .map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            labels: item
                .get("labels")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default(),
            web_url: item
                .get("web_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            updated_at: item
                .get("updated_at")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect())
}

// ============================================================================
// Asana REST API v1 Client
// ============================================================================

const ASANA_API_BASE: &str = "https://app.asana.com/api/1.0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsanaWorkspace {
    pub gid: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsanaProject {
    pub gid: String,
    pub name: String,
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsanaSection {
    pub gid: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsanaSubtask {
    pub gid: String,
    pub name: String,
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsanaTask {
    pub gid: String,
    pub name: String,
    pub completed: bool,
    pub due_on: Option<String>,
    pub assignee_name: Option<String>,
    pub notes: String,
    pub permalink_url: String,
    pub projects: Vec<String>,
    pub section_gid: Option<String>,
    pub section_name: Option<String>,
    pub subtasks: Vec<AsanaSubtask>,
}

/// Combined board snapshot: ordered sections (columns) and tasks tagged with their section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsanaBoardData {
    pub sections: Vec<AsanaSection>,
    pub tasks: Vec<AsanaTask>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsanaStory {
    pub gid: String,
    pub created_at: String,
    pub author: String,
    pub text: String,
    pub resource_subtype: String,
}

/// Live Asana REST API v1 client (`https://app.asana.com/api/1.0`).
#[derive(Debug, Clone)]
pub struct AsanaClient {
    token: Option<String>,
}

impl AsanaClient {
    pub fn from_settings(settings: &AsanaSettings) -> Self {
        Self {
            token: settings.resolved_token(),
        }
    }

    pub fn has_token(&self) -> bool {
        self.token.as_ref().is_some_and(|t| !t.is_empty())
    }

    fn request(&self, method: &str, path: &str, json_body: Option<&str>) -> Result<String, String> {
        let tok = self
            .token
            .as_deref()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| "Asana Personal Access Token is not configured".to_string())?;
        let auth = format!("Bearer {tok}");
        let url = format!("{ASANA_API_BASE}{path}");
        let headers = [("Authorization", auth.as_str())];
        let (status, body) = curl_http_request(method, &url, &headers, json_body)?;
        ensure_http_ok(status, body, "Asana")
    }

    /// Verifies token via `GET /users/me`, returning `(gid, display_name)`.
    pub fn test_connection(&self) -> Result<(String, String), String> {
        let body = self.request("GET", "/users/me?opt_fields=gid,name,email", None)?;
        let val: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let data = val.get("data").unwrap_or(&val);
        let gid = data
            .get("gid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let name = data
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("Asana User");
        let email = data.get("email").and_then(Value::as_str).unwrap_or("");
        let label = if email.is_empty() {
            name.to_string()
        } else {
            format!("{name} <{email}>")
        };
        Ok((gid, label))
    }

    /// Lists all Asana workspaces accessible to the user.
    pub fn list_workspaces(&self) -> Result<Vec<AsanaWorkspace>, String> {
        let body = self.request("GET", "/workspaces?limit=100", None)?;
        parse_asana_workspaces_json(&body)
    }

    /// Lists active projects inside a workspace.
    pub fn list_projects(&self, workspace_gid: &str) -> Result<Vec<AsanaProject>, String> {
        let ws = url_encode_component(workspace_gid);
        let body = self.request(
            "GET",
            &format!(
                "/workspaces/{ws}/projects?archived=false&opt_fields=gid,name,archived&limit=100"
            ),
            None,
        )?;
        parse_asana_projects_json(&body)
    }

    /// Lists sections (board columns) in an Asana project.
    pub fn list_project_sections(&self, project_gid: &str) -> Result<Vec<AsanaSection>, String> {
        let pg = url_encode_component(project_gid);
        let body = self.request(
            "GET",
            &format!("/projects/{pg}/sections?opt_fields=gid,name&limit=100"),
            None,
        )?;
        parse_asana_sections_json(&body)
    }

    /// Resolves the current user's My Tasks list (`user_task_list`) GID for `workspace_gid`.
    pub fn get_user_task_list_gid(&self, workspace_gid: &str) -> Result<String, String> {
        let ws = url_encode_component(workspace_gid);
        let body = self.request(
            "GET",
            &format!("/users/me/user_task_list?workspace={ws}&opt_fields=gid,name"),
            None,
        )?;
        let val: Value =
            serde_json::from_str(&body).map_err(|e| format!("parse user_task_list: {e}"))?;
        val.get("data")
            .and_then(|d| d.get("gid"))
            .and_then(Value::as_str)
            .map(String::from)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing user_task_list gid".to_string())
    }

    /// Lists sections (columns) inside the user's My Tasks board (`user_task_list`).
    pub fn list_user_task_list_sections(&self, utl_gid: &str) -> Result<Vec<AsanaSection>, String> {
        let u = url_encode_component(utl_gid);
        let body = self.request(
            "GET",
            &format!("/user_task_lists/{u}/sections?opt_fields=gid,name&limit=100"),
            None,
        )?;
        parse_asana_sections_json(&body)
    }

    /// Lists tasks AND board sections together for either a Project or My Tasks.
    pub fn list_board(
        &self,
        workspace_gid: &str,
        project_gid: Option<&str>,
        my_tasks_only: bool,
        include_completed: bool,
    ) -> Result<AsanaBoardData, String> {
        let fields = "gid,name,completed,due_on,assignee.name,notes,permalink_url,projects.name,assignee_section.gid,assignee_section.name,memberships.project.gid,memberships.section.gid,memberships.section.name";
        let completed_param = if include_completed {
            ""
        } else {
            "&completed_since=now"
        };

        let target_project = if !my_tasks_only {
            project_gid.filter(|s| !s.trim().is_empty())
        } else {
            None
        };

        if let Some(pg) = target_project {
            let sections = self.list_project_sections(pg).unwrap_or_default();
            let path = format!(
                "/projects/{}/tasks?opt_fields={fields}&limit=100{completed_param}",
                url_encode_component(pg)
            );
            let body = self.request("GET", &path, None)?;
            let tasks = parse_asana_tasks_json_for_scope(&body, Some(pg))?;
            return Ok(AsanaBoardData { sections, tasks });
        }

        if workspace_gid.trim().is_empty() {
            return Err("Select an Asana workspace first".into());
        }

        // My Tasks mode: try user_task_list sections + tasks; fall back to /tasks?assignee=me.
        let mut sections = Vec::new();
        if let Ok(utl_gid) = self.get_user_task_list_gid(workspace_gid) {
            sections = self
                .list_user_task_list_sections(&utl_gid)
                .unwrap_or_default();
            let path = format!(
                "/user_task_lists/{}/tasks?opt_fields={fields}&limit=100{completed_param}",
                url_encode_component(&utl_gid)
            );
            if let Ok(body) = self.request("GET", &path, None) {
                if let Ok(tasks) = parse_asana_tasks_json_for_scope(&body, None) {
                    return Ok(AsanaBoardData { sections, tasks });
                }
            }
        }

        let path = format!(
            "/tasks?assignee=me&workspace={}&opt_fields={fields}&limit=100{completed_param}",
            url_encode_component(workspace_gid)
        );
        let body = self.request("GET", &path, None)?;
        let tasks = parse_asana_tasks_json_for_scope(&body, None)?;
        Ok(AsanaBoardData { sections, tasks })
    }

    /// Lists tasks either for the selected project or assigned to `me` in the workspace.
    pub fn list_tasks(
        &self,
        workspace_gid: &str,
        project_gid: Option<&str>,
        my_tasks_only: bool,
        include_completed: bool,
    ) -> Result<Vec<AsanaTask>, String> {
        Ok(self
            .list_board(workspace_gid, project_gid, my_tasks_only, include_completed)?
            .tasks)
    }

    /// Moves a task into `section_gid` (`POST /sections/:section_gid/addTask`).
    /// Works for both Project board sections and My Tasks user task list sections.
    pub fn move_task_to_section(
        &self,
        task_gid: &str,
        section_gid: &str,
        insert_before: Option<&str>,
    ) -> Result<(), String> {
        let sg = url_encode_component(section_gid);
        let mut data = serde_json::json!({ "task": task_gid });
        if let Some(before) = insert_before.filter(|s| !s.trim().is_empty()) {
            data["insert_before"] = serde_json::json!(before);
        }
        let payload = serde_json::json!({ "data": data }).to_string();
        self.request("POST", &format!("/sections/{sg}/addTask"), Some(&payload))?;
        Ok(())
    }

    /// Loads full details + subtasks for a single task.
    pub fn get_task_details(&self, task_gid: &str) -> Result<AsanaTask, String> {
        let tg = url_encode_component(task_gid);
        let fields = "gid,name,completed,due_on,assignee.name,notes,permalink_url,projects.name";
        let body = self.request("GET", &format!("/tasks/{tg}?opt_fields={fields}"), None)?;
        let mut task = parse_asana_single_task_json(&body)?;
        if let Ok(sub_body) = self.request(
            "GET",
            &format!("/tasks/{tg}/subtasks?opt_fields=gid,name,completed&limit=50"),
            None,
        ) {
            if let Ok(subs) = parse_asana_subtasks_json(&sub_body) {
                task.subtasks = subs;
            }
        }
        Ok(task)
    }

    /// Lists comments and recent activity stories on a task.
    pub fn list_task_stories(&self, task_gid: &str) -> Result<Vec<AsanaStory>, String> {
        let tg = url_encode_component(task_gid);
        let body = self.request(
            "GET",
            &format!(
                "/tasks/{tg}/stories?opt_fields=gid,created_at,created_by.name,text,resource_subtype&limit=50"
            ),
            None,
        )?;
        parse_asana_stories_json(&body)
    }

    /// Marks an Asana task completed or incomplete (`PUT /tasks/:gid`).
    pub fn set_task_completed(&self, task_gid: &str, completed: bool) -> Result<(), String> {
        let tg = url_encode_component(task_gid);
        let payload = serde_json::json!({ "data": { "completed": completed } }).to_string();
        self.request("PUT", &format!("/tasks/{tg}"), Some(&payload))?;
        Ok(())
    }

    /// Adds a comment story to an Asana task (`POST /tasks/:gid/stories`).
    pub fn add_task_comment(&self, task_gid: &str, text: &str) -> Result<(), String> {
        let tg = url_encode_component(task_gid);
        let payload = serde_json::json!({ "data": { "text": text } }).to_string();
        self.request("POST", &format!("/tasks/{tg}/stories"), Some(&payload))?;
        Ok(())
    }

    /// Creates a new Asana task in the selected workspace / project (and optionally moves
    /// it into a specific board section).
    pub fn create_task(
        &self,
        workspace_gid: &str,
        project_gid: Option<&str>,
        name: &str,
        notes: &str,
    ) -> Result<AsanaTask, String> {
        self.create_task_in_section(workspace_gid, project_gid, None, name, notes)
    }

    /// Creates a new Asana task and optionally places it directly into `section_gid`.
    pub fn create_task_in_section(
        &self,
        workspace_gid: &str,
        project_gid: Option<&str>,
        section_gid: Option<&str>,
        name: &str,
        notes: &str,
    ) -> Result<AsanaTask, String> {
        if workspace_gid.trim().is_empty() {
            return Err("Asana workspace is required to create a task".into());
        }
        let mut data = serde_json::json!({
            "workspace": workspace_gid,
            "name": name,
            "notes": notes,
            "assignee": "me"
        });
        if let Some(pg) = project_gid.filter(|s| !s.trim().is_empty()) {
            data["projects"] = serde_json::json!([pg]);
        }
        let payload = serde_json::json!({ "data": data }).to_string();
        let body = self.request("POST", "/tasks", Some(&payload))?;
        let mut task = parse_asana_single_task_json(&body)?;
        if let Some(sg) = section_gid.filter(|s| !s.trim().is_empty()) {
            let _ = self.move_task_to_section(&task.gid, sg, None);
            task.section_gid = Some(sg.to_string());
        }
        Ok(task)
    }
}

pub fn parse_asana_workspaces_json(body: &str) -> Result<Vec<AsanaWorkspace>, String> {
    let val: Value = serde_json::from_str(body).map_err(|e| format!("parse workspaces: {e}"))?;
    let arr = val
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` array in Asana workspaces response".to_string())?;
    Ok(arr
        .iter()
        .map(|w| AsanaWorkspace {
            gid: w
                .get("gid")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            name: w
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect())
}

pub fn parse_asana_projects_json(body: &str) -> Result<Vec<AsanaProject>, String> {
    let val: Value = serde_json::from_str(body).map_err(|e| format!("parse projects: {e}"))?;
    let arr = val
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` array in Asana projects response".to_string())?;
    Ok(arr
        .iter()
        .map(|p| AsanaProject {
            gid: p
                .get("gid")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            name: p
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            archived: p.get("archived").and_then(Value::as_bool).unwrap_or(false),
        })
        .collect())
}

pub fn parse_asana_sections_json(body: &str) -> Result<Vec<AsanaSection>, String> {
    let val: Value = serde_json::from_str(body).map_err(|e| format!("parse sections: {e}"))?;
    let arr = val
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` array in Asana sections response".to_string())?;
    Ok(arr
        .iter()
        .map(|s| AsanaSection {
            gid: s
                .get("gid")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            name: s
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect())
}

fn extract_task_section(t: &Value, project_gid: Option<&str>) -> (Option<String>, Option<String>) {
    // 1. In Project view, prefer the membership matching `project_gid`.
    if let Some(pg) = project_gid {
        if let Some(memberships) = t.get("memberships").and_then(Value::as_array) {
            for m in memberships {
                let mp = m
                    .get("project")
                    .and_then(|p| p.get("gid"))
                    .and_then(Value::as_str);
                if mp == Some(pg) {
                    if let Some(sec) = m.get("section") {
                        let sg = sec.get("gid").and_then(Value::as_str).map(String::from);
                        let sn = sec.get("name").and_then(Value::as_str).map(String::from);
                        if sg.is_some() {
                            return (sg, sn);
                        }
                    }
                }
            }
        }
    }

    // 2. In My Tasks view, prefer `assignee_section`.
    if let Some(sec) = t.get("assignee_section") {
        let sg = sec.get("gid").and_then(Value::as_str).map(String::from);
        let sn = sec.get("name").and_then(Value::as_str).map(String::from);
        if sg.is_some() {
            return (sg, sn);
        }
    }

    // 3. Fallback to first membership's section if present.
    if let Some(memberships) = t.get("memberships").and_then(Value::as_array) {
        for m in memberships {
            if let Some(sec) = m.get("section") {
                let sg = sec.get("gid").and_then(Value::as_str).map(String::from);
                let sn = sec.get("name").and_then(Value::as_str).map(String::from);
                if sg.is_some() {
                    return (sg, sn);
                }
            }
        }
    }

    (None, None)
}

fn task_from_value(t: &Value, project_gid: Option<&str>) -> AsanaTask {
    let (section_gid, section_name) = extract_task_section(t, project_gid);
    AsanaTask {
        gid: t
            .get("gid")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        name: t
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        completed: t.get("completed").and_then(Value::as_bool).unwrap_or(false),
        due_on: t.get("due_on").and_then(Value::as_str).map(String::from),
        assignee_name: t
            .get("assignee")
            .and_then(|a| a.get("name"))
            .and_then(Value::as_str)
            .map(String::from),
        notes: t
            .get("notes")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        permalink_url: t
            .get("permalink_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        projects: t
            .get("projects")
            .and_then(Value::as_array)
            .map(|ps| {
                ps.iter()
                    .filter_map(|p| p.get("name").and_then(Value::as_str).map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        section_gid,
        section_name,
        subtasks: Vec::new(),
    }
}

pub fn parse_asana_tasks_json(body: &str) -> Result<Vec<AsanaTask>, String> {
    parse_asana_tasks_json_for_scope(body, None)
}

pub fn parse_asana_tasks_json_for_scope(
    body: &str,
    project_gid: Option<&str>,
) -> Result<Vec<AsanaTask>, String> {
    let val: Value = serde_json::from_str(body).map_err(|e| format!("parse tasks: {e}"))?;
    let arr = val
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` array in Asana tasks response".to_string())?;
    Ok(arr
        .iter()
        .map(|t| task_from_value(t, project_gid))
        .collect())
}

pub fn parse_asana_single_task_json(body: &str) -> Result<AsanaTask, String> {
    let val: Value = serde_json::from_str(body).map_err(|e| format!("parse task: {e}"))?;
    let data = val.get("data").unwrap_or(&val);
    Ok(task_from_value(data, None))
}

pub fn parse_asana_subtasks_json(body: &str) -> Result<Vec<AsanaSubtask>, String> {
    let val: Value = serde_json::from_str(body).map_err(|e| format!("parse subtasks: {e}"))?;
    let arr = val
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` array in Asana subtasks response".to_string())?;
    Ok(arr
        .iter()
        .map(|s| AsanaSubtask {
            gid: s
                .get("gid")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            name: s
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            completed: s.get("completed").and_then(Value::as_bool).unwrap_or(false),
        })
        .collect())
}

pub fn parse_asana_stories_json(body: &str) -> Result<Vec<AsanaStory>, String> {
    let val: Value = serde_json::from_str(body).map_err(|e| format!("parse stories: {e}"))?;
    let arr = val
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "missing `data` array in Asana stories response".to_string())?;
    Ok(arr
        .iter()
        .filter_map(|s| {
            let text = s.get("text").and_then(Value::as_str).unwrap_or("").trim();
            if text.is_empty() {
                return None;
            }
            Some(AsanaStory {
                gid: s
                    .get("gid")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                created_at: s
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                author: s
                    .get("created_by")
                    .and_then(|u| u.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("System")
                    .to_string(),
                text: text.to_string(),
                resource_subtype: s
                    .get("resource_subtype")
                    .and_then(Value::as_str)
                    .unwrap_or("comment_added")
                    .to_string(),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_fix_prompt_lists_each_finding() {
        let comments = [
            AiReviewComment {
                path: "src/app.rs".into(),
                line: Some(42),
                severity: "critical".into(),
                body: "Unwrap on user input\npanics on empty text.".into(),
                suggestion: Some("let n = s.parse().ok()?;".into()),
            },
            AiReviewComment {
                path: String::new(),
                line: None,
                severity: "nit".into(),
                body: "Name the constant.".into(),
                suggestion: Some("  ".into()),
            },
        ];
        let p = build_review_fix_prompt("Git commit abc123 (`Fix login`)", &comments);
        assert!(p.starts_with("Fix these findings from a code review of Git commit abc123"));
        assert!(p.contains(
            "\n1. [critical] src/app.rs:42\n   Unwrap on user input\n   panics on empty text.\n   Suggested change:\n   ```\n   let n = s.parse().ok()?;\n   ```\n"
        ));
        assert!(
            p.ends_with("\n2. [nit] general\n   Name the constant.\n"),
            "{p}"
        );

        let nested = [AiReviewComment {
            path: "README.md".into(),
            line: Some(3),
            severity: "suggestion".into(),
            body: "Show an example.".into(),
            suggestion: Some("\n    indented();\n```rust\nfn main() {}\n```\n".into()),
        }];
        let p = build_review_fix_prompt("x", &nested);
        assert!(
            p.contains("   Suggested change:\n   ````\n       indented();\n   ```rust\n"),
            "{p}"
        );
        assert!(p.ends_with("   ```\n   ````\n"), "{p}");
    }

    #[test]
    fn detects_gitlab_urls_across_ssh_scp_and_https() {
        assert_eq!(
            detect_gitlab_from_remote_url("git@gitlab.com:acme/backend/player.git"),
            Some(("https://gitlab.com".into(), "acme/backend/player".into()))
        );
        assert_eq!(
            detect_gitlab_from_remote_url("ssh://git@gitlab.etech.pw:2222/team/service.git"),
            Some(("https://gitlab.etech.pw".into(), "team/service".into()))
        );
        assert_eq!(
            detect_gitlab_from_remote_url("https://gitlab.etech.pw/team/service.git"),
            Some(("https://gitlab.etech.pw".into(), "team/service".into()))
        );
        assert_eq!(
            detect_gitlab_from_remote_url("http://10.0.0.5:8080/org/app"),
            Some(("http://10.0.0.5:8080".into(), "org/app".into()))
        );
        assert_eq!(detect_gitlab_from_remote_url("invalid"), None);
    }

    #[test]
    fn generates_branch_slugs_and_encodes_urls() {
        assert_eq!(
            branch_name_from_task("feat", Some("42"), "Fix Redis Timeout & Retry!"),
            "feat/42-fix-redis-timeout-retry"
        );
        assert_eq!(
            url_encode_component("team/sub-group/player"),
            "team%2Fsub-group%2Fplayer"
        );
        assert_eq!(escape_curl_config_value("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }

    #[test]
    fn parses_gitlab_and_asana_rest_payloads() {
        let mrs = parse_gitlab_mrs_json(
            r#"[{"iid":17,"title":"Add Docker stats","description":"Live stats","author":{"username":"alex"},"source_branch":"feat/docker","target_branch":"main","state":"opened","draft":false,"head_pipeline":{"status":"success"},"web_url":"https://gitlab.com/org/repo/-/merge_requests/17","labels":["backend"]}]"#,
        )
        .unwrap();
        assert_eq!(mrs.len(), 1);
        assert_eq!(mrs[0].mr.iid, 17);
        assert_eq!(mrs[0].mr.pipeline_status.as_deref(), Some("success"));

        let discussions = parse_gitlab_discussions_json(
            r#"[{"id":"d1","notes":[{"id":1,"system":false,"resolved":false,"author":{"username":"reviewer"},"body":"```suggestion:-0+0\nlet ok = true;\n```","created_at":"2026-12-01","position":{"new_path":"src/main.rs","new_line":12}}]}]"#,
        )
        .unwrap();
        assert_eq!(discussions.len(), 1);
        assert_eq!(discussions[0].rel_path.as_deref(), Some("src/main.rs"));
        assert_eq!(discussions[0].line, Some(12));

        let tasks = parse_asana_tasks_json(
            r#"{"data":[{"gid":"12001","name":"Implement GitLab panel","completed":false,"due_on":"2026-12-10","assignee":{"name":"Ivan"},"notes":"Show MRs and CI","permalink_url":"https://app.asana.com/0/1/12001","projects":[{"name":"GLCode"}]}]}"#,
        )
        .unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].gid, "12001");
        assert_eq!(tasks[0].assignee_name.as_deref(), Some("Ivan"));
        assert_eq!(tasks[0].projects, vec!["GLCode"]);

        let stories = parse_asana_stories_json(
            r#"{"data":[{"gid":"s1","created_at":"2026-12-06T12:00:00Z","created_by":{"name":"Ivan"},"text":"Ready for review","resource_subtype":"comment_added"}]}"#,
        )
        .unwrap();
        assert_eq!(stories.len(), 1);
        assert_eq!(stories[0].text, "Ready for review");

        let sections = parse_asana_sections_json(
            r#"{"data":[{"gid":"sec1","name":"To Do"},{"gid":"sec2","name":"In Progress"}]}"#,
        )
        .unwrap();
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[1].name, "In Progress");

        let board_tasks = parse_asana_tasks_json_for_scope(
            r#"{"data":[{"gid":"t1","name":"Build Kanban","completed":false,"notes":"","permalink_url":"","projects":[],"memberships":[{"project":{"gid":"proj1"},"section":{"gid":"sec2","name":"In Progress"}}]}]}"#,
            Some("proj1"),
        )
        .unwrap();
        assert_eq!(board_tasks[0].section_gid.as_deref(), Some("sec2"));
        assert_eq!(board_tasks[0].section_name.as_deref(), Some("In Progress"));

        let (refs, files) = parse_gitlab_mr_changes_json(
            r#"{"diff_refs":{"base_sha":"aaa","start_sha":"bbb","head_sha":"ccc"},"changes":[{"old_path":"a.go","new_path":"a.go","diff":"@@ -1,1 +1,2 @@\n+x := 1","new_file":false,"deleted_file":false,"renamed_file":false}]}"#,
        )
        .unwrap();
        assert_eq!(refs.head_sha, "ccc");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].new_path, "a.go");

        let fenced = "Here is my review:\n```json\n{\"summary\":\"Looks good with 1 bug\",\"comments\":[{\"path\":\"src/app.go\",\"line\":18,\"severity\":\"critical\",\"body\":\"Nil dereference\",\"suggestion\":\"if x != nil { return x }\"}]}\n```\n";
        let rep = parse_ai_review_report(fenced);
        assert_eq!(rep.summary, "Looks good with 1 bug");
        assert_eq!(rep.comments.len(), 1);
        assert_eq!(rep.comments[0].line, Some(18));
        let md = format_gitlab_review_comment(&rep.comments[0]);
        assert!(md.contains("**[CRITICAL]**"));
        assert!(md.contains("```suggestion:-0+0"));

        let plain = parse_ai_review_report("All changes look clean and safe.");
        assert_eq!(plain.summary, "All changes look clean and safe.");
        assert!(plain.comments.is_empty());
    }

    #[test]
    fn resolves_tokens_with_direct_and_env_refs() {
        assert_eq!(
            resolve_secret_token("env:NONEXISTENT_GLCODE_VAR_12345", "direct-tok"),
            Some("direct-tok".into())
        );
        assert_eq!(
            resolve_secret_token("env:NONEXISTENT_GLCODE_VAR_12345", ""),
            None
        );
    }
}

#[cfg(test)]
mod token_origin_tests {
    use super::*;

    fn settings(base: &str, origin: &str) -> GitLabSettings {
        GitLabSettings {
            base_url: base.into(),
            project_path: "g/r".into(),
            token_ref: String::new(),
            token: "glpat-secret".into(),
            token_origin: origin.into(),
        }
    }

    #[test]
    fn token_is_only_sent_to_its_own_https_origin() {
        let own = settings("https://gitlab.example.com", "https://gitlab.example.com");
        assert_eq!(own.resolved_token().as_deref(), Some("glpat-secret"));
        // A repository pointing base_url at another host does not get the token.
        let evil = settings("https://evil.example", "https://gitlab.example.com");
        assert!(evil.resolved_token().is_none());
        assert!(evil.token_withheld());
        // Never over plain HTTP to a remote host.
        let http = settings("http://gitlab.example.com", "http://gitlab.example.com");
        assert!(http.resolved_token().is_none());
        let local = settings("http://localhost:8080", "http://localhost:8080");
        assert!(local.resolved_token().is_some());
        assert_eq!(
            url_origin("HTTPS://user:pw@GitLab.Example.com:8443/api?x").as_deref(),
            Some("https://gitlab.example.com:8443")
        );
    }
}
