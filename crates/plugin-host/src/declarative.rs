use std::fs;
use std::path::{Component, Path, PathBuf};

use glcode_plugin_api::{
    check_api_compatibility, current_api_version, ApiVersionError, DapAdapterSpec,
    GrammarContribution, KeymapContribution, LspServerSpec, ManifestError, PluginManifest,
    PluginTier, ProjectTemplateContribution, ThemeContribution,
};
use semver::Version;
use thiserror::Error;

/// Errors returned when loading a Tier 1 declarative plugin from disk.
#[derive(Debug, Error)]
pub enum DeclarativeLoadError {
    #[error("failed to read '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("manifest error in '{path}': {source}")]
    Manifest {
        path: PathBuf,
        #[source]
        source: ManifestError,
    },
    #[error("plugin '{id}' has tier {tier:?}, expected Declarative")]
    WrongTier { id: String, tier: PluginTier },
    #[error("API version mismatch for plugin '{id}': {source}")]
    IncompatibleApi {
        id: String,
        #[source]
        source: Box<ApiVersionError>,
    },
    #[error("declarative asset path '{rel_path}' escapes plugin directory")]
    PathTraversal { rel_path: String },
    #[error("invalid JSON schema in '{path}': {source}")]
    InvalidJsonSchema {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Loaded color theme file from a declarative plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedThemeAsset {
    pub contribution: ThemeContribution,
    pub resolved_path: PathBuf,
    pub raw_content: String,
}

/// Loaded snippet definition file from a declarative plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSnippetAsset {
    pub language: String,
    pub resolved_path: PathBuf,
    pub raw_content: String,
}

/// Loaded keymap profile file from a declarative plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedKeymapAsset {
    pub contribution: KeymapContribution,
    pub resolved_path: PathBuf,
    pub raw_content: String,
}

/// Loaded and parsed JSON Schema binding from a declarative plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedJsonSchemaAsset {
    pub file_match: Vec<String>,
    pub resolved_path: PathBuf,
    pub schema: serde_json::Value,
}

/// Fully loaded Tier 1 declarative plugin (zero code execution).
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedDeclarativePlugin {
    pub manifest: PluginManifest,
    pub root_dir: PathBuf,
    pub themes: Vec<LoadedThemeAsset>,
    pub snippets: Vec<LoadedSnippetAsset>,
    pub keymaps: Vec<LoadedKeymapAsset>,
    pub json_schemas: Vec<LoadedJsonSchemaAsset>,
    pub project_templates: Vec<ProjectTemplateContribution>,
    pub grammars: Vec<GrammarContribution>,
    pub lsp_servers: Vec<LspServerSpec>,
    pub dap_adapters: Vec<DapAdapterSpec>,
}

/// Load a Tier 1 declarative plugin from `dir` containing `plugin.toml` using the current host API version.
pub fn load_declarative_plugin(
    dir: &Path,
) -> Result<LoadedDeclarativePlugin, DeclarativeLoadError> {
    load_declarative_plugin_with_host_api(dir, &current_api_version())
}

/// Load a Tier 1 declarative plugin from `dir`, validating against `host_api_version`.
///
/// Strictly enforces zero code execution and prevents any declared asset path from
/// escaping `dir` via relative `..`, absolute paths, or symlinks.
pub fn load_declarative_plugin_with_host_api(
    dir: &Path,
    host_api_version: &Version,
) -> Result<LoadedDeclarativePlugin, DeclarativeLoadError> {
    let canonical_root = fs::canonicalize(dir).map_err(|source| DeclarativeLoadError::Io {
        path: dir.to_path_buf(),
        source,
    })?;

    let manifest_path = canonical_root.join("plugin.toml");
    let raw_manifest =
        fs::read_to_string(&manifest_path).map_err(|source| DeclarativeLoadError::Io {
            path: manifest_path.clone(),
            source,
        })?;

    let manifest = PluginManifest::from_toml_str(&raw_manifest).map_err(|source| {
        DeclarativeLoadError::Manifest {
            path: manifest_path.clone(),
            source,
        }
    })?;

    if manifest.tier != PluginTier::Declarative {
        return Err(DeclarativeLoadError::WrongTier {
            id: manifest.id.clone(),
            tier: manifest.tier,
        });
    }

    check_api_compatibility(host_api_version, &manifest.api_version).map_err(|source| {
        DeclarativeLoadError::IncompatibleApi {
            id: manifest.id.clone(),
            source: Box::new(source),
        }
    })?;

    let mut themes = Vec::with_capacity(manifest.contributions.themes.len());
    for theme in &manifest.contributions.themes {
        let resolved_path = resolve_safe_asset_path(&canonical_root, &theme.path)?;
        let raw_content =
            fs::read_to_string(&resolved_path).map_err(|source| DeclarativeLoadError::Io {
                path: resolved_path.clone(),
                source,
            })?;
        themes.push(LoadedThemeAsset {
            contribution: theme.clone(),
            resolved_path,
            raw_content,
        });
    }

    let mut snippets = Vec::with_capacity(manifest.contributions.snippets.len());
    for snippet in &manifest.contributions.snippets {
        let resolved_path = resolve_safe_asset_path(&canonical_root, &snippet.path)?;
        let raw_content =
            fs::read_to_string(&resolved_path).map_err(|source| DeclarativeLoadError::Io {
                path: resolved_path.clone(),
                source,
            })?;
        snippets.push(LoadedSnippetAsset {
            language: snippet.language.clone(),
            resolved_path,
            raw_content,
        });
    }

    let mut keymaps = Vec::with_capacity(manifest.contributions.keymaps.len());
    for keymap in &manifest.contributions.keymaps {
        let resolved_path = resolve_safe_asset_path(&canonical_root, &keymap.path)?;
        let raw_content =
            fs::read_to_string(&resolved_path).map_err(|source| DeclarativeLoadError::Io {
                path: resolved_path.clone(),
                source,
            })?;
        keymaps.push(LoadedKeymapAsset {
            contribution: keymap.clone(),
            resolved_path,
            raw_content,
        });
    }

    let mut json_schemas = Vec::with_capacity(manifest.contributions.json_schemas.len());
    for schema_contrib in &manifest.contributions.json_schemas {
        let resolved_path = resolve_safe_asset_path(&canonical_root, &schema_contrib.schema_path)?;
        let raw_json =
            fs::read_to_string(&resolved_path).map_err(|source| DeclarativeLoadError::Io {
                path: resolved_path.clone(),
                source,
            })?;
        let schema: serde_json::Value = serde_json::from_str(&raw_json).map_err(|source| {
            DeclarativeLoadError::InvalidJsonSchema {
                path: resolved_path.clone(),
                source,
            }
        })?;
        json_schemas.push(LoadedJsonSchemaAsset {
            file_match: schema_contrib.file_match.clone(),
            resolved_path,
            schema,
        });
    }

    let project_templates = manifest.contributions.project_templates.clone();
    let grammars = manifest.contributions.grammars.clone();
    let lsp_servers = manifest.contributions.lsp_servers.clone();
    let dap_adapters = manifest.contributions.dap_adapters.clone();

    Ok(LoadedDeclarativePlugin {
        manifest,
        root_dir: canonical_root,
        themes,
        snippets,
        keymaps,
        json_schemas,
        project_templates,
        grammars,
        lsp_servers,
        dap_adapters,
    })
}

fn resolve_safe_asset_path(
    canonical_root: &Path,
    rel_path: &str,
) -> Result<PathBuf, DeclarativeLoadError> {
    if rel_path.trim().is_empty() || rel_path.contains('\0') {
        return Err(DeclarativeLoadError::PathTraversal {
            rel_path: rel_path.to_string(),
        });
    }

    let candidate = Path::new(rel_path);
    if candidate.is_absolute() {
        return Err(DeclarativeLoadError::PathTraversal {
            rel_path: rel_path.to_string(),
        });
    }

    for comp in candidate.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(DeclarativeLoadError::PathTraversal {
                rel_path: rel_path.to_string(),
            });
        }
    }

    let joined = canonical_root.join(candidate);
    let canonical_target =
        fs::canonicalize(&joined).map_err(|source| DeclarativeLoadError::Io {
            path: joined,
            source,
        })?;

    if !canonical_target.starts_with(canonical_root) {
        return Err(DeclarativeLoadError::PathTraversal {
            rel_path: rel_path.to_string(),
        });
    }

    Ok(canonical_target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "glcode-decl-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn loads_declarative_plugin_assets_from_directory() {
        let dir = make_temp_dir("valid");
        fs::create_dir_all(dir.join("themes")).unwrap();
        fs::create_dir_all(dir.join("snippets")).unwrap();
        fs::create_dir_all(dir.join("keymaps")).unwrap();
        fs::create_dir_all(dir.join("schemas")).unwrap();

        fs::write(
            dir.join("themes/nordic-slate.toml"),
            "[ui]\nbackground = \"#12161c\"\n",
        )
        .unwrap();
        fs::write(
            dir.join("snippets/go.json"),
            r#"{"err":{"body":"if err != nil {}"}}"#,
        )
        .unwrap();
        fs::write(
            dir.join("keymaps/compat.toml"),
            "[bindings]\nsearch = \"Shift+Shift\"\n",
        )
        .unwrap();
        fs::write(
            dir.join("schemas/app.schema.json"),
            r#"{"type":"object","properties":{"port":{"type":"integer"}}}"#,
        )
        .unwrap();

        let manifest = r#"
id = "community.pack.starter"
name = "Starter Declarative Pack"
version = "0.2.0"
api_version = "0.1.0"
tier = "declarative"
description = "Themes, snippets, keymap, schema, and LSP config"
author = "GLCode Contributors"
license = "MIT"

[[contributions.themes]]
id = "community.nordic-slate"
name = "Nordic Slate"
variant = "dark"
path = "themes/nordic-slate.toml"

[[contributions.snippets]]
language = "go"
path = "snippets/go.json"

[[contributions.keymaps]]
id = "community.compat"
name = "Compat Keymap"
path = "keymaps/compat.toml"

[[contributions.json_schemas]]
file_match = ["app.config.json"]
schema_path = "schemas/app.schema.json"

[[contributions.project_templates]]
id = "go-cli"
name = "Go CLI App"
language = "go"
description = "Minimal Go CLI starter"

[[contributions.lsp_servers]]
id = "taplo"
languages = ["toml"]
command = "taplo"
args = ["lsp", "stdio"]
root_markers = ["Cargo.toml"]

[[contributions.dap_adapters]]
id = "dlv"
languages = ["go"]
command = "dlv"
args = ["dap"]
transport = { kind = "stdio" }
"#;
        fs::write(dir.join("plugin.toml"), manifest).unwrap();

        let loaded = load_declarative_plugin(&dir).expect("load declarative plugin");
        assert_eq!(loaded.manifest.id, "community.pack.starter");
        assert_eq!(loaded.themes.len(), 1);
        assert!(loaded.themes[0].raw_content.contains("#12161c"));
        assert_eq!(loaded.snippets.len(), 1);
        assert_eq!(loaded.keymaps.len(), 1);
        assert_eq!(loaded.json_schemas.len(), 1);
        assert_eq!(loaded.json_schemas[0].schema["type"], "object");
        assert_eq!(loaded.project_templates.len(), 1);
        assert_eq!(loaded.lsp_servers.len(), 1);
        assert_eq!(loaded.dap_adapters.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_asset_path_traversal_outside_plugin_dir() {
        let dir = make_temp_dir("escape");
        let manifest = r#"
id = "community.bad.traversal"
name = "Traversal Attempt"
version = "0.1.0"
api_version = "0.1.0"
tier = "declarative"

[[contributions.themes]]
id = "bad.theme"
name = "Bad"
variant = "dark"
path = "../../etc/passwd"
"#;
        fs::write(dir.join("plugin.toml"), manifest).unwrap();

        let err = load_declarative_plugin(&dir).unwrap_err();
        assert!(matches!(err, DeclarativeLoadError::PathTraversal { .. }));

        let _ = fs::remove_dir_all(&dir);
    }
}
