use serde::{Deserialize, Serialize};

/// Risk classification displayed in plugin installation permission prompts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

/// Human-readable description of a requested capability for the installation UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityPrompt {
    pub capability: String,
    pub risk_level: RiskLevel,
    pub title: String,
    pub description: String,
}

/// Capability-based permission model.
///
/// Plugins declare required capabilities in `plugin.toml`. Any host call outside
/// the granted `PermissionSet` is denied by the sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Capability {
    /// Read files inside the active workspace.
    FsRead,
    /// Create, modify, or delete files inside the active workspace.
    FsWrite,
    /// Perform outbound network requests restricted to an explicit domain allowlist.
    Network {
        #[serde(default)]
        allowed_domains: Vec<String>,
    },
    /// Execute external programs restricted to an explicit binary allowlist.
    Exec {
        #[serde(default)]
        allowed_programs: Vec<String>,
    },
    /// Read credentials/tokens from the OS secret store scoped to this plugin.
    Secrets,
}

impl Capability {
    /// Canonical WIT enum identifier matching `wit/glcode-plugin.wit`.
    pub fn wit_name(&self) -> &'static str {
        match self {
            Capability::FsRead => "fs-read",
            Capability::FsWrite => "fs-write",
            Capability::Network { .. } => "network",
            Capability::Exec { .. } => "exec",
            Capability::Secrets => "secrets",
        }
    }

    /// Risk rating for user consent dialogs.
    pub fn risk_level(&self) -> RiskLevel {
        match self {
            Capability::FsRead => RiskLevel::Low,
            Capability::FsWrite => RiskLevel::Medium,
            Capability::Network { .. } => RiskLevel::Medium,
            Capability::Exec { .. } => RiskLevel::High,
            Capability::Secrets => RiskLevel::High,
        }
    }

    /// Human-readable prompt string suitable for an installation approval UI.
    pub fn prompt_description(&self) -> String {
        match self {
            Capability::FsRead => "Read files inside the opened workspace directory.".to_string(),
            Capability::FsWrite => {
                "Create, modify, and delete files inside the opened workspace directory."
                    .to_string()
            }
            Capability::Network { allowed_domains } => {
                if allowed_domains.is_empty() {
                    "Network access requested, but no allowed domains are configured.".to_string()
                } else {
                    format!(
                        "Send network requests only to the following domains: {}.",
                        allowed_domains.join(", ")
                    )
                }
            }
            Capability::Exec { allowed_programs } => {
                if allowed_programs.is_empty() {
                    "Process execution requested, but no allowed programs are configured."
                        .to_string()
                } else {
                    format!(
                        "Launch external programs restricted to: {}.",
                        allowed_programs.join(", ")
                    )
                }
            }
            Capability::Secrets => {
                "Access plugin-scoped secrets stored in the operating system keychain.".to_string()
            }
        }
    }

    /// Structured installation UI prompt metadata for this capability.
    pub fn to_prompt(&self) -> CapabilityPrompt {
        let title = match self {
            Capability::FsRead => "Read workspace files",
            Capability::FsWrite => "Modify workspace files",
            Capability::Network { .. } => "Network access",
            Capability::Exec { .. } => "Run external processes",
            Capability::Secrets => "Access stored secrets",
        };
        CapabilityPrompt {
            capability: self.wit_name().to_string(),
            risk_level: self.risk_level(),
            title: title.to_string(),
            description: self.prompt_description(),
        }
    }
}

/// Effective permission set granted to a plugin instance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionSet {
    capabilities: Vec<Capability>,
}

impl PermissionSet {
    /// Construct a `PermissionSet` from declared capabilities.
    pub fn new(capabilities: Vec<Capability>) -> Self {
        Self { capabilities }
    }

    /// Construct an empty permission set (all privileged operations denied).
    pub fn empty() -> Self {
        Self {
            capabilities: Vec::new(),
        }
    }

    /// Raw capabilities held by this set.
    pub fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }

    /// True when no privileged capabilities are granted.
    pub fn is_empty(&self) -> bool {
        self.capabilities.is_empty()
    }

    /// Whether workspace read access is granted.
    pub fn allows_fs_read(&self) -> bool {
        self.capabilities
            .iter()
            .any(|cap| matches!(cap, Capability::FsRead))
    }

    /// Whether workspace write access is granted.
    pub fn allows_fs_write(&self) -> bool {
        self.capabilities
            .iter()
            .any(|cap| matches!(cap, Capability::FsWrite))
    }

    /// Whether any network access (at least one valid allowlist domain) is granted.
    pub fn has_any_network(&self) -> bool {
        self.capabilities.iter().any(|cap| match cap {
            Capability::Network { allowed_domains } => {
                allowed_domains.iter().any(|d| !d.trim().is_empty())
            }
            _ => false,
        })
    }

    /// Whether outbound network requests to `host` are permitted.
    ///
    /// Supports exact case-insensitive domain matching (e.g. `api.gitlab.com`) and
    /// explicit wildcard subdomain patterns (`*.gitlab.com` matches `api.gitlab.com`
    /// and `registry.sub.gitlab.com`, but NOT `gitlab.com` or `evilgitlab.com`).
    pub fn allows_network(&self, host: &str) -> bool {
        let Some(normalized_host) = normalize_host(host) else {
            return false;
        };

        self.capabilities.iter().any(|cap| match cap {
            Capability::Network { allowed_domains } => allowed_domains
                .iter()
                .any(|pattern| domain_matches(&normalized_host, pattern)),
            _ => false,
        })
    }

    /// Whether any program execution permission is granted.
    pub fn has_any_exec(&self) -> bool {
        self.capabilities.iter().any(|cap| match cap {
            Capability::Exec { allowed_programs } => {
                allowed_programs.iter().any(|p| !p.trim().is_empty())
            }
            _ => false,
        })
    }

    /// Whether invoking `program` is explicitly permitted by an `Exec` allowlist.
    ///
    /// Exact matching prevents path-spoofing attacks (e.g. allowlisting `"gopls"`
    /// permits `"gopls"`, not `"/tmp/malicious/gopls"`).
    pub fn allows_exec(&self, program: &str) -> bool {
        let candidate = program.trim();
        if candidate.is_empty() || candidate.contains('\0') {
            return false;
        }

        self.capabilities.iter().any(|cap| match cap {
            Capability::Exec { allowed_programs } => allowed_programs
                .iter()
                .any(|allowed| !allowed.trim().is_empty() && allowed.trim() == candidate),
            _ => false,
        })
    }

    /// Whether plugin-scoped secret access is granted.
    pub fn allows_secrets(&self) -> bool {
        self.capabilities
            .iter()
            .any(|cap| matches!(cap, Capability::Secrets))
    }

    /// Structured installation UI prompts for every capability in this set.
    pub fn install_prompts(&self) -> Vec<CapabilityPrompt> {
        self.capabilities
            .iter()
            .map(Capability::to_prompt)
            .collect()
    }

    /// Multi-line human-readable summary of all requested permissions.
    pub fn human_summary(&self) -> String {
        if self.capabilities.is_empty() {
            return "No special permissions required (sandboxed pure plugin).".to_string();
        }
        self.capabilities
            .iter()
            .map(|c| format!("- [{}] {}", c.wit_name(), c.prompt_description()))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn normalize_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(char::is_whitespace)
    {
        return None;
    }

    // Handle optional `[ipv6]:port` or `host:port`.
    let host_only = if let Some(rest) = trimmed.strip_prefix('[') {
        rest.split(']').next()?
    } else if let Some((h, port)) = trimmed.rsplit_once(':') {
        if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() {
            h
        } else {
            return None;
        }
    } else {
        trimmed
    };

    let normalized = host_only.trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn domain_matches(normalized_host: &str, raw_pattern: &str) -> bool {
    let pattern = raw_pattern
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if pattern.is_empty() {
        return false;
    }
    if pattern == "*" {
        return true;
    }
    if let Some(suffix) = pattern.strip_prefix("*.") {
        if suffix.is_empty() {
            return false;
        }
        if let Some(prefix) = normalized_host.strip_suffix(suffix) {
            return prefix.ends_with('.') && prefix.len() > 1;
        }
        return false;
    }
    normalized_host == pattern
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_permissions_deny_everything() {
        let perms = PermissionSet::empty();
        assert!(!perms.allows_fs_read());
        assert!(!perms.allows_fs_write());
        assert!(!perms.allows_network("gitlab.com"));
        assert!(!perms.allows_exec("gopls"));
        assert!(!perms.allows_secrets());
        assert!(perms.install_prompts().is_empty());
        assert!(perms.human_summary().contains("No special permissions"));
    }

    #[test]
    fn network_domain_allowlist_and_wildcards() {
        let perms = PermissionSet::new(vec![Capability::Network {
            allowed_domains: vec!["gitlab.com".into(), "*.example.org".into()],
        }]);

        assert!(perms.allows_network("gitlab.com"));
        assert!(perms.allows_network("GITLAB.COM:443"));
        assert!(!perms.allows_network("api.gitlab.com"));
        assert!(!perms.allows_network("evilgitlab.com"));

        assert!(perms.allows_network("api.example.org"));
        assert!(perms.allows_network("sub.api.example.org"));
        assert!(!perms.allows_network("example.org"));
        assert!(!perms.allows_network("badexample.org"));
        assert!(!perms.allows_network(""));
        assert!(!perms.allows_network("gitlab.com/path"));
    }

    #[test]
    fn exec_allowlist_denies_spoofed_paths_and_unlisted_binaries() {
        let perms = PermissionSet::new(vec![Capability::Exec {
            allowed_programs: vec!["gopls".into(), "/usr/bin/dlv".into()],
        }]);

        assert!(perms.allows_exec("gopls"));
        assert!(perms.allows_exec("/usr/bin/dlv"));
        assert!(!perms.allows_exec("/tmp/evil/gopls"));
        assert!(!perms.allows_exec("rm"));
        assert!(!perms.allows_exec(""));
    }

    #[test]
    fn install_prompts_are_human_readable() {
        let perms = PermissionSet::new(vec![
            Capability::FsRead,
            Capability::Network {
                allowed_domains: vec!["gitlab.com".into()],
            },
            Capability::Exec {
                allowed_programs: vec!["docker".into()],
            },
            Capability::Secrets,
        ]);

        let prompts = perms.install_prompts();
        assert_eq!(prompts.len(), 4);
        assert_eq!(prompts[0].risk_level, RiskLevel::Low);
        assert!(prompts[1].description.contains("gitlab.com"));
        assert!(prompts[2].description.contains("docker"));
        assert_eq!(prompts[2].risk_level, RiskLevel::High);
        assert_eq!(prompts[3].capability, "secrets");
    }
}
