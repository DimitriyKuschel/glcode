//! Pure-Rust Kubernetes `kubeconfig` YAML parser, context/namespace switcher,
//! and default `KUBECONFIG` / `~/.kube/config` discovery.
//!
//! Security note: raw bearer tokens and inline private key
//! material are never retained in plaintext inside [`KubeUser`]; only presence
//! flags and file/exec references are stored.

use crate::error::{K8sError, K8sResult};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Cluster endpoint entry from `clusters:` in kubeconfig.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KubeCluster {
    pub name: String,
    pub server: String,
    pub certificate_authority: Option<String>,
    pub has_inline_ca_data: bool,
    pub insecure_skip_tls_verify: bool,
}

/// User authentication metadata from `users:` in kubeconfig.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KubeUser {
    pub name: String,
    pub username: Option<String>,
    pub client_certificate: Option<String>,
    pub client_key: Option<String>,
    pub exec_command: Option<String>,
    pub has_token: bool,
    pub has_inline_cert_data: bool,
}

/// Context binding a cluster, user, and optional default namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KubeContext {
    pub name: String,
    pub cluster: String,
    pub user: String,
    pub namespace: Option<String>,
}

/// Parsed Kubernetes `kubeconfig` structure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KubeConfig {
    pub current_context: Option<String>,
    pub clusters: Vec<KubeCluster>,
    pub contexts: Vec<KubeContext>,
    pub users: Vec<KubeUser>,
}

impl KubeConfig {
    /// Parses a Kubernetes kubeconfig YAML document.
    ///
    /// Supports both standard kubectl key ordering (`- cluster:\n    ...\n  name: ...`)
    /// and name-first ordering (`- name: ...\n  cluster:\n    ...`).
    pub fn parse_yaml(content: &str) -> K8sResult<Self> {
        parse_kubeconfig_yaml(content)
    }

    /// Loads and parses a kubeconfig file from disk.
    pub fn load_from_file(path: &Path) -> K8sResult<Self> {
        let content = fs::read_to_string(path)?;
        Self::parse_yaml(&content)
    }

    /// Returns candidate kubeconfig file paths from `KUBECONFIG` (colon/semicolon
    /// separated) or `~/.kube/config`.
    pub fn discover_paths() -> Vec<PathBuf> {
        if let Ok(raw) = std::env::var("KUBECONFIG") {
            let sep = if cfg!(windows) { ';' } else { ':' };
            let paths: Vec<PathBuf> = raw
                .split(sep)
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .collect();
            if !paths.is_empty() {
                return paths;
            }
        }
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return vec![PathBuf::from(home).join(".kube").join("config")];
        }
        Vec::new()
    }

    /// Discovers and merges default kubeconfig file(s) from `KUBECONFIG` or
    /// `~/.kube/config`.
    pub fn discover_default() -> K8sResult<Self> {
        let paths = Self::discover_paths();
        let mut merged = KubeConfig::default();
        let mut loaded_any = false;

        for path in paths {
            if path.is_file() {
                let cfg = Self::load_from_file(&path)?;
                merged.merge(cfg);
                loaded_any = true;
            }
        }

        if !loaded_any {
            return Err(K8sError::KubeConfigNotFound);
        }
        Ok(merged)
    }

    /// Merges another kubeconfig into `self` following kubectl precedence
    /// (first occurrence wins for `current-context` and named entries).
    pub fn merge(&mut self, other: KubeConfig) {
        if self.current_context.is_none() {
            self.current_context = other.current_context;
        }
        for cluster in other.clusters {
            if !self.clusters.iter().any(|c| c.name == cluster.name) {
                self.clusters.push(cluster);
            }
        }
        for ctx in other.contexts {
            if !self.contexts.iter().any(|c| c.name == ctx.name) {
                self.contexts.push(ctx);
            }
        }
        for user in other.users {
            if !self.users.iter().any(|u| u.name == user.name) {
                self.users.push(user);
            }
        }
    }

    /// Returns the active [`KubeContext`] referenced by `current_context`.
    pub fn current_context(&self) -> Option<&KubeContext> {
        let active = self.current_context.as_deref()?;
        self.contexts.iter().find(|c| c.name == active)
    }

    /// Returns the active namespace (or `"default"` if unset).
    pub fn current_namespace(&self) -> &str {
        self.current_context()
            .and_then(|c| c.namespace.as_deref())
            .filter(|ns| !ns.is_empty())
            .unwrap_or("default")
    }

    /// Switches `current_context` to an existing context name.
    pub fn switch_context(&mut self, context_name: &str) -> K8sResult<&KubeContext> {
        if !self.contexts.iter().any(|c| c.name == context_name) {
            return Err(K8sError::ContextNotFound(context_name.to_string()));
        }
        self.current_context = Some(context_name.to_string());
        Ok(self
            .contexts
            .iter()
            .find(|c| c.name == context_name)
            .expect("context verified above"))
    }

    /// Updates the default namespace on the active context.
    pub fn set_namespace(&mut self, namespace: impl Into<String>) -> K8sResult<()> {
        let active = self
            .current_context
            .clone()
            .ok_or(K8sError::NoActiveContext)?;
        let ctx = self
            .contexts
            .iter_mut()
            .find(|c| c.name == active)
            .ok_or(K8sError::ContextNotFound(active))?;
        let ns = namespace.into();
        ctx.namespace = if ns.trim().is_empty() { None } else { Some(ns) };
        Ok(())
    }

    pub fn cluster_for_context(&self, context_name: &str) -> Option<&KubeCluster> {
        let ctx = self.contexts.iter().find(|c| c.name == context_name)?;
        self.clusters.iter().find(|cl| cl.name == ctx.cluster)
    }

    pub fn user_for_context(&self, context_name: &str) -> Option<&KubeUser> {
        let ctx = self.contexts.iter().find(|c| c.name == context_name)?;
        self.users.iter().find(|u| u.name == ctx.user)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopSection {
    None,
    Clusters,
    Contexts,
    Users,
}

#[derive(Debug, Default)]
struct PendingCluster {
    name: String,
    server: String,
    ca: Option<String>,
    has_ca_data: bool,
    insecure: bool,
}

#[derive(Debug, Default)]
struct PendingContext {
    name: String,
    cluster: String,
    user: String,
    namespace: Option<String>,
}

#[derive(Debug, Default)]
struct PendingUser {
    name: String,
    username: Option<String>,
    client_cert: Option<String>,
    client_key: Option<String>,
    exec_command: Option<String>,
    has_token: bool,
    has_cert_data: bool,
    in_exec: bool,
    exec_indent: usize,
}

enum PendingItem {
    Cluster(PendingCluster),
    Context(PendingContext),
    User(PendingUser),
}

fn flush_item(cfg: &mut KubeConfig, pending: Option<PendingItem>) {
    match pending {
        Some(PendingItem::Cluster(c)) if !c.name.is_empty() => {
            cfg.clusters.push(KubeCluster {
                name: c.name,
                server: c.server,
                certificate_authority: c.ca,
                has_inline_ca_data: c.has_ca_data,
                insecure_skip_tls_verify: c.insecure,
            });
        }
        Some(PendingItem::Context(c)) if !c.name.is_empty() => {
            cfg.contexts.push(KubeContext {
                name: c.name,
                cluster: c.cluster,
                user: c.user,
                namespace: c.namespace,
            });
        }
        Some(PendingItem::User(u)) if !u.name.is_empty() => {
            cfg.users.push(KubeUser {
                name: u.name,
                username: u.username,
                client_certificate: u.client_cert,
                client_key: u.client_key,
                exec_command: u.exec_command,
                has_token: u.has_token,
                has_inline_cert_data: u.has_cert_data,
            });
        }
        _ => {}
    }
}

fn parse_kubeconfig_yaml(content: &str) -> K8sResult<KubeConfig> {
    let mut cfg = KubeConfig::default();
    let mut section = TopSection::None;
    let mut pending: Option<PendingItem> = None;
    let mut item_dash_indent: Option<usize> = None;

    for raw_line in content.lines() {
        let stripped = strip_yaml_comment(raw_line);
        let trimmed = stripped.trim();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
            continue;
        }
        let indent = leading_spaces(raw_line);

        // Top-level keys (`indent == 0`) or list items at `indent == 0` under a top-level key.
        if indent == 0 && !trimmed.starts_with('-') {
            flush_item(&mut cfg, pending.take());
            item_dash_indent = None;

            if let Some((key, val)) = split_yaml_kv(trimmed) {
                match key {
                    "current-context" => {
                        let v = unquote(val);
                        cfg.current_context = if v.is_empty() { None } else { Some(v) };
                        section = TopSection::None;
                    }
                    "clusters" => section = TopSection::Clusters,
                    "contexts" => section = TopSection::Contexts,
                    "users" => section = TopSection::Users,
                    _ => section = TopSection::None,
                }
            }
            continue;
        }

        if section == TopSection::None {
            continue;
        }

        // Detect start of a new list item in clusters/contexts/users.
        let is_new_list_item = if trimmed.starts_with("- ") || trimmed == "-" {
            match item_dash_indent {
                None => {
                    item_dash_indent = Some(indent);
                    true
                }
                Some(d_ind) => indent == d_ind,
            }
        } else {
            false
        };

        if is_new_list_item {
            flush_item(&mut cfg, pending.take());
            pending = Some(match section {
                TopSection::Clusters => PendingItem::Cluster(PendingCluster::default()),
                TopSection::Contexts => PendingItem::Context(PendingContext::default()),
                TopSection::Users => PendingItem::User(PendingUser::default()),
                TopSection::None => unreachable!(),
            });

            let after_dash = trimmed.strip_prefix('-').unwrap_or("").trim();
            if !after_dash.is_empty() {
                if let Some((k, v)) = split_yaml_kv(after_dash) {
                    apply_kv(pending.as_mut(), indent + 2, indent + 2, k, v);
                }
            }
            continue;
        }

        // Property line inside the active list item.
        if let Some((k, v)) = split_yaml_kv(trimmed) {
            let top_key_indent = item_dash_indent.unwrap_or(0) + 2;
            apply_kv(pending.as_mut(), indent, top_key_indent, k, v);
        }
    }

    flush_item(&mut cfg, pending.take());
    Ok(cfg)
}

fn apply_kv(
    pending: Option<&mut PendingItem>,
    indent: usize,
    top_key_indent: usize,
    key: &str,
    raw_val: &str,
) {
    let val = unquote(raw_val);
    match pending {
        Some(PendingItem::Cluster(c)) => match key {
            "name" if indent <= top_key_indent => c.name = val,
            "server" => c.server = val,
            "certificate-authority" if !val.is_empty() => {
                c.ca = Some(val);
            }
            "certificate-authority-data" if !val.is_empty() => {
                c.has_ca_data = true;
            }
            "insecure-skip-tls-verify" => {
                c.insecure = val.eq_ignore_ascii_case("true") || val == "1";
            }
            _ => {}
        },
        Some(PendingItem::Context(c)) => match key {
            "name" if indent <= top_key_indent => c.name = val,
            "cluster" => c.cluster = val,
            "user" => c.user = val,
            "namespace" if !val.is_empty() => {
                c.namespace = Some(val);
            }
            _ => {}
        },
        Some(PendingItem::User(u)) => {
            if u.in_exec && indent <= u.exec_indent {
                u.in_exec = false;
            }
            if u.in_exec {
                if key == "command" && !val.is_empty() {
                    u.exec_command = Some(val);
                }
                return;
            }
            match key {
                "name" if indent <= top_key_indent => u.name = val,
                "username" if !val.is_empty() => {
                    u.username = Some(val);
                }
                "client-certificate" if !val.is_empty() => {
                    u.client_cert = Some(val);
                }
                "client-key" if !val.is_empty() => {
                    u.client_key = Some(val);
                }
                "client-certificate-data" | "client-key-data" if !val.is_empty() => {
                    u.has_cert_data = true;
                }
                "token" | "password" if !val.is_empty() => {
                    u.has_token = true;
                }
                "exec" => {
                    u.in_exec = true;
                    u.exec_indent = indent;
                }
                _ => {}
            }
        }
        None => {}
    }
}

pub(crate) fn leading_spaces(line: &str) -> usize {
    line.bytes().take_while(|&b| b == b' ').count()
}

pub(crate) fn strip_yaml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b'#' if !in_single && !in_double && (i == 0 || bytes[i - 1].is_ascii_whitespace()) => {
                return &line[..i];
            }
            _ => {}
        }
    }
    line
}

pub(crate) fn split_yaml_kv(line: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let bytes = line.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'\'' if !in_double => in_single = !in_single,
            b'"' if !in_single => in_double = !in_double,
            b':' if !in_single
                && !in_double
                && (i + 1 == bytes.len() || bytes[i + 1].is_ascii_whitespace()) =>
            {
                return Some((line[..i].trim(), line[i + 1..].trim()));
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}
