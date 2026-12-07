use std::collections::BTreeMap;

use semver::Version;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::capabilities::{Capability, PermissionSet};

/// Errors returned when parsing or validating a `plugin.toml` manifest.
#[derive(Debug, Error)]
pub enum ManifestError {
    #[error("failed to parse plugin.toml: {0}")]
    TomlParse(#[from] toml::de::Error),
    #[error("failed to serialize plugin.toml: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
    #[error("invalid plugin manifest: {0}")]
    Validation(String),
}

/// Three-tier extension model (declarative, WebAssembly, external process).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginTier {
    /// Tier 1: pure manifest + static assets, zero code execution.
    Declarative,
    /// Tier 2: WebAssembly Component Model / core module inside capability sandbox.
    Wasm,
    /// Tier 3: external JSON-RPC 2.0 process over stdio with explicit `Exec` permission.
    ExternalProcess,
}

/// Theme polarity classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeVariant {
    Dark,
    Light,
    HighContrast,
}

/// Color theme contribution (clean-room TOML theme file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeContribution {
    pub id: String,
    pub name: String,
    pub variant: ThemeVariant,
    pub path: String,
}

/// Language code snippets contribution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetContribution {
    pub language: String,
    pub path: String,
}

/// Keymap / compatibility shortcut profile contribution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapContribution {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// JSON/YAML/TOML schema binding by glob file patterns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonSchemaContribution {
    pub file_match: Vec<String>,
    pub schema_path: String,
}

/// New project template / generator specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectTemplateContribution {
    pub id: String,
    pub name: String,
    pub language: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Tree-sitter grammar binding for syntax highlighting & indexing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrammarContribution {
    pub language: String,
    pub scope_name: String,
    #[serde(default)]
    pub extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm_path: Option<String>,
}

/// Declarative LSP server registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspServerSpec {
    pub id: String,
    pub languages: Vec<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub root_markers: Vec<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
}

/// DAP transport mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DapTransport {
    Stdio,
    Tcp { default_port: u16 },
}

/// Declarative DAP debug adapter specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DapAdapterSpec {
    pub id: String,
    pub languages: Vec<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub transport: DapTransport,
}

/// Command Palette action contribution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandContribution {
    pub id: String,
    pub title: String,
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
}

/// Docked panel placement in the IDE shell (UI-agnostic logical slot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelLocation {
    Left,
    Right,
    Bottom,
}

/// Declarative panel registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelContribution {
    pub id: String,
    pub title: String,
    pub location: PanelLocation,
}

/// Framework integration metadata (routes, inspections, generators, endpoints).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameworkContribution {
    pub id: String,
    pub name: String,
    pub language: String,
    #[serde(default)]
    pub root_markers: Vec<String>,
    #[serde(default)]
    pub features: Vec<String>,
}

/// All declarative contributions a plugin can expose via `plugin.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarativeContributions {
    #[serde(default)]
    pub themes: Vec<ThemeContribution>,
    #[serde(default)]
    pub snippets: Vec<SnippetContribution>,
    #[serde(default)]
    pub keymaps: Vec<KeymapContribution>,
    #[serde(default)]
    pub json_schemas: Vec<JsonSchemaContribution>,
    #[serde(default)]
    pub project_templates: Vec<ProjectTemplateContribution>,
    #[serde(default)]
    pub grammars: Vec<GrammarContribution>,
    #[serde(default)]
    pub lsp_servers: Vec<LspServerSpec>,
    #[serde(default)]
    pub dap_adapters: Vec<DapAdapterSpec>,
    #[serde(default)]
    pub commands: Vec<CommandContribution>,
    #[serde(default)]
    pub panels: Vec<PanelContribution>,
    #[serde(default)]
    pub frameworks: Vec<FrameworkContribution>,
}

/// Parsed `plugin.toml` manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: Version,
    pub api_version: Version,
    pub tier: PluginTier,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub contributions: DeclarativeContributions,
}

impl PluginManifest {
    /// Parse and validate a `plugin.toml` document.
    pub fn from_toml_str(src: &str) -> Result<Self, ManifestError> {
        let manifest: Self = toml::from_str(src)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Serialize the manifest back to canonical TOML.
    pub fn to_toml_string(&self) -> Result<String, ManifestError> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Validate structural invariants of the manifest.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if !is_valid_plugin_id(&self.id) {
            return Err(ManifestError::Validation(format!(
                "invalid plugin id '{}': must contain ASCII lowercase letters, digits, '.', '-', or '_'",
                self.id
            )));
        }
        if self.name.trim().is_empty() {
            return Err(ManifestError::Validation(
                "plugin name must not be empty".to_string(),
            ));
        }

        match self.tier {
            PluginTier::Declarative => {
                if self.entry.is_some() {
                    return Err(ManifestError::Validation(
                        "declarative plugins must not specify an executable entry".to_string(),
                    ));
                }
            }
            PluginTier::Wasm => {
                let entry = self
                    .entry
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ManifestError::Validation(
                            "wasm plugins must specify a relative .wasm entry path".to_string(),
                        )
                    })?;
                if entry.contains("..") || entry.starts_with('/') || entry.starts_with('\\') {
                    return Err(ManifestError::Validation(format!(
                        "wasm entry path '{}' must be relative to the plugin directory",
                        entry
                    )));
                }
            }
            PluginTier::ExternalProcess => {
                let entry = self
                    .entry
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ManifestError::Validation(
                            "external_process plugins must specify an executable entry".to_string(),
                        )
                    })?;
                if entry.contains('\0') {
                    return Err(ManifestError::Validation(
                        "external_process entry contains NUL byte".to_string(),
                    ));
                }
            }
        }

        Ok(())
    }

    /// Build the effective `PermissionSet` declared by this manifest.
    pub fn permission_set(&self) -> PermissionSet {
        PermissionSet::new(self.capabilities.clone())
    }
}

fn is_valid_plugin_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 128 {
        return false;
    }
    if id.starts_with('.') || id.ends_with('.') || id.contains("..") {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_toml_roundtrip() {
        let manifest = PluginManifest {
            id: "glcode.demo.inspector".to_string(),
            name: "Demo Inspector".to_string(),
            version: Version::new(1, 2, 3),
            api_version: Version::new(0, 1, 0),
            tier: PluginTier::Wasm,
            description: "Inspects workspace files safely".to_string(),
            author: "GLCode Contributors".to_string(),
            license: "Apache-2.0".to_string(),
            entry: Some("plugin.wasm".to_string()),
            capabilities: vec![
                Capability::FsRead,
                Capability::Network {
                    allowed_domains: vec!["api.gitlab.com".to_string()],
                },
                Capability::Exec {
                    allowed_programs: vec!["gopls".to_string()],
                },
                Capability::Secrets,
            ],
            contributions: DeclarativeContributions {
                themes: vec![ThemeContribution {
                    id: "glcode.obsidian".to_string(),
                    name: "GLCode Obsidian".to_string(),
                    variant: ThemeVariant::Dark,
                    path: "themes/obsidian.toml".to_string(),
                }],
                lsp_servers: vec![LspServerSpec {
                    id: "gopls".to_string(),
                    languages: vec!["go".to_string()],
                    command: "gopls".to_string(),
                    args: vec!["serve".to_string()],
                    root_markers: vec!["go.mod".to_string()],
                    settings: BTreeMap::from([("staticcheck".to_string(), "true".to_string())]),
                }],
                commands: vec![CommandContribution {
                    id: "demo.run".to_string(),
                    title: "Run Demo Inspection".to_string(),
                    category: "Demo".to_string(),
                    shortcut: Some("Ctrl+Alt+D".to_string()),
                }],
                panels: vec![PanelContribution {
                    id: "demo.panel".to_string(),
                    title: "Demo Results".to_string(),
                    location: PanelLocation::Bottom,
                }],
                ..Default::default()
            },
        };

        let toml_text = manifest.to_toml_string().expect("serialize toml");
        let parsed = PluginManifest::from_toml_str(&toml_text).expect("parse toml");
        assert_eq!(parsed, manifest);
    }

    #[test]
    fn declarative_plugin_rejects_code_entry() {
        let raw = r#"
id = "glcode.bad.declarative"
name = "Bad Declarative"
version = "0.1.0"
api_version = "0.1.0"
tier = "declarative"
entry = "sneaky.wasm"
"#;
        let err = PluginManifest::from_toml_str(raw).unwrap_err();
        assert!(err.to_string().contains("declarative plugins must not"));
    }

    #[test]
    fn wasm_plugin_rejects_traversal_entry() {
        let raw = r#"
id = "glcode.bad.wasm"
name = "Bad Wasm"
version = "0.1.0"
api_version = "0.1.0"
tier = "wasm"
entry = "../escape.wasm"
"#;
        let err = PluginManifest::from_toml_str(raw).unwrap_err();
        assert!(err.to_string().contains("relative"));
    }
}
