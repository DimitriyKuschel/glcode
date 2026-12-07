use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use glcode_plugin_api::{
    check_api_compatibility, current_api_version, ApiVersionError, CommandContribution,
    DapAdapterSpec, FrameworkContribution, JsonSchemaContribution, LspServerSpec, ManifestError,
    PanelContribution, PluginManifest, PluginTier, ThemeContribution, UiNode,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::builtins::builtin_plugins;
use crate::declarative::{
    load_declarative_plugin_with_host_api, DeclarativeLoadError, LoadedDeclarativePlugin,
};
use crate::wasm_sandbox::{
    validate_wasm_plugin, SandboxError, ValidatedWasmPlugin, WasmSandboxConfig,
};

/// Enablement state of an installed plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    Enabled,
    Disabled,
}

/// Errors managed by the unified [`PluginHost`].
#[derive(Debug, Error)]
pub enum HostError {
    #[error("plugin '{0}' is already registered")]
    AlreadyRegistered(String),
    #[error("plugin '{0}' is not registered")]
    NotFound(String),
    #[error("manifest validation failed: {0}")]
    Manifest(#[from] ManifestError),
    #[error("API compatibility error for plugin '{id}': {source}")]
    IncompatibleApi {
        id: String,
        #[source]
        source: Box<ApiVersionError>,
    },
    #[error("declarative load error: {0}")]
    Declarative(Box<DeclarativeLoadError>),
    #[error("WASM sandbox validation error: {0}")]
    WasmSandbox(Box<SandboxError>),
    #[error("plugin '{id}' has tier {actual:?}, expected {expected:?}")]
    TierMismatch {
        id: String,
        expected: PluginTier,
        actual: PluginTier,
    },
    #[error("external process plugin '{id}' requires Capability::Exec for '{program}'")]
    MissingExecCapability { id: String, program: String },
    #[error("built-in plugin '{0}' cannot be uninstalled (disable it instead)")]
    CannotUninstallBuiltin(String),
    #[error("plugin installation error: {0}")]
    InstallError(String),
    #[error("I/O error: {0}")]
    Io(String),
}

impl From<DeclarativeLoadError> for HostError {
    fn from(err: DeclarativeLoadError) -> Self {
        Self::Declarative(Box::new(err))
    }
}

impl From<SandboxError> for HostError {
    fn from(err: SandboxError) -> Self {
        Self::WasmSandbox(Box::new(err))
    }
}

/// A plugin managed by [`PluginHost`] across any of the 3 tiers.
#[derive(Debug, Clone)]
pub struct RegisteredPlugin {
    pub manifest: PluginManifest,
    pub state: PluginState,
    pub builtin: bool,
    pub root_dir: Option<PathBuf>,
    pub declarative_assets: Option<LoadedDeclarativePlugin>,
    pub wasm_info: Option<ValidatedWasmPlugin>,
    pub custom_panels: Vec<(String, String, UiNode)>,
}

/// Unified 3-tier GLCode plugin host.
#[derive(Debug, Clone)]
pub struct PluginHost {
    host_api_version: Version,
    plugins: BTreeMap<String, RegisteredPlugin>,
}

impl Default for PluginHost {
    fn default() -> Self {
        Self::new(current_api_version())
    }
}

impl PluginHost {
    /// Create an empty plugin host running at `host_api_version`.
    pub fn new(host_api_version: Version) -> Self {
        Self {
            host_api_version,
            plugins: BTreeMap::new(),
        }
    }

    /// Create a plugin host pre-populated with all built-in first-party plugins.
    pub fn with_builtins() -> Result<Self, HostError> {
        let mut host = Self::default();
        host.register_builtin_plugins()?;
        Ok(host)
    }

    pub fn host_api_version(&self) -> &Version {
        &self.host_api_version
    }

    /// Register all built-in first-party manifests (`glcode.lang.*`, `glcode.tool.*`).
    pub fn register_builtin_plugins(&mut self) -> Result<usize, HostError> {
        let builtins = builtin_plugins();
        let count = builtins.len();
        for manifest in builtins {
            self.register_manifest(manifest, true)?;
        }
        Ok(count)
    }

    /// Register a declarative or metadata-only plugin manifest directly.
    pub fn register_manifest(
        &mut self,
        manifest: PluginManifest,
        builtin: bool,
    ) -> Result<(), HostError> {
        self.preflight_manifest(&manifest)?;
        if manifest.tier == PluginTier::ExternalProcess {
            self.verify_external_exec(&manifest)?;
        }
        let id = manifest.id.clone();
        self.plugins.insert(
            id,
            RegisteredPlugin {
                manifest,
                state: PluginState::Enabled,
                builtin,
                root_dir: None,
                declarative_assets: None,
                wasm_info: None,
                custom_panels: Vec::new(),
            },
        );
        Ok(())
    }

    /// Load and register a Tier 1 declarative plugin from a directory on disk.
    pub fn load_declarative_dir(&mut self, dir: &Path) -> Result<String, HostError> {
        let loaded = load_declarative_plugin_with_host_api(dir, &self.host_api_version)?;
        let id = loaded.manifest.id.clone();
        if self.plugins.contains_key(&id) {
            return Err(HostError::AlreadyRegistered(id));
        }

        let manifest = loaded.manifest.clone();
        let root_dir = loaded.root_dir.clone();
        self.plugins.insert(
            id.clone(),
            RegisteredPlugin {
                manifest,
                state: PluginState::Enabled,
                builtin: false,
                root_dir: Some(root_dir),
                declarative_assets: Some(loaded),
                wasm_info: None,
                custom_panels: Vec::new(),
            },
        );
        Ok(id)
    }

    /// Validate and register a Tier 2 WASM plugin binary against the sandbox policy.
    pub fn register_wasm_plugin(
        &mut self,
        manifest: PluginManifest,
        wasm_bytes: &[u8],
        config: &WasmSandboxConfig,
    ) -> Result<ValidatedWasmPlugin, HostError> {
        self.register_wasm_plugin_at(manifest, wasm_bytes, config, None)
    }

    pub(crate) fn register_wasm_plugin_at(
        &mut self,
        manifest: PluginManifest,
        wasm_bytes: &[u8],
        config: &WasmSandboxConfig,
        root_dir: Option<PathBuf>,
    ) -> Result<ValidatedWasmPlugin, HostError> {
        if manifest.tier != PluginTier::Wasm {
            return Err(HostError::TierMismatch {
                id: manifest.id.clone(),
                expected: PluginTier::Wasm,
                actual: manifest.tier,
            });
        }
        self.preflight_manifest(&manifest)?;

        let permissions = manifest.permission_set();
        let validated = validate_wasm_plugin(wasm_bytes, &permissions, config)?;

        let id = manifest.id.clone();
        self.plugins.insert(
            id,
            RegisteredPlugin {
                manifest,
                state: PluginState::Enabled,
                builtin: false,
                root_dir,
                declarative_assets: None,
                wasm_info: Some(validated.clone()),
                custom_panels: Vec::new(),
            },
        );
        Ok(validated)
    }

    /// Validate and register a Tier 3 external JSON-RPC process plugin manifest.
    pub fn register_external_plugin(&mut self, manifest: PluginManifest) -> Result<(), HostError> {
        self.register_external_plugin_at(manifest, None)
    }

    pub(crate) fn register_external_plugin_at(
        &mut self,
        manifest: PluginManifest,
        root_dir: Option<PathBuf>,
    ) -> Result<(), HostError> {
        if manifest.tier != PluginTier::ExternalProcess {
            return Err(HostError::TierMismatch {
                id: manifest.id.clone(),
                expected: PluginTier::ExternalProcess,
                actual: manifest.tier,
            });
        }
        self.preflight_manifest(&manifest)?;
        self.verify_external_exec(&manifest)?;

        let id = manifest.id.clone();
        self.plugins.insert(
            id,
            RegisteredPlugin {
                manifest,
                state: PluginState::Enabled,
                builtin: false,
                root_dir,
                declarative_assets: None,
                wasm_info: None,
                custom_panels: Vec::new(),
            },
        );
        Ok(())
    }

    /// Attach a declarative UI-DSL panel tree emitted by a registered plugin.
    pub fn attach_ui_panel(
        &mut self,
        plugin_id: &str,
        panel_id: impl Into<String>,
        title: impl Into<String>,
        root: UiNode,
    ) -> Result<(), HostError> {
        let entry = self
            .plugins
            .get_mut(plugin_id)
            .ok_or_else(|| HostError::NotFound(plugin_id.to_string()))?;
        entry
            .custom_panels
            .push((panel_id.into(), title.into(), root));
        Ok(())
    }

    /// Enable an installed plugin.
    pub fn enable(&mut self, plugin_id: &str) -> Result<(), HostError> {
        let plugin = self
            .plugins
            .get_mut(plugin_id)
            .ok_or_else(|| HostError::NotFound(plugin_id.to_string()))?;
        plugin.state = PluginState::Enabled;
        Ok(())
    }

    /// Disable an installed plugin without uninstalling it.
    pub fn disable(&mut self, plugin_id: &str) -> Result<(), HostError> {
        let plugin = self
            .plugins
            .get_mut(plugin_id)
            .ok_or_else(|| HostError::NotFound(plugin_id.to_string()))?;
        plugin.state = PluginState::Disabled;
        Ok(())
    }

    /// Toggle a plugin between `Enabled` and `Disabled`, returning the new state.
    pub fn toggle(&mut self, plugin_id: &str) -> Result<PluginState, HostError> {
        let plugin = self
            .plugins
            .get_mut(plugin_id)
            .ok_or_else(|| HostError::NotFound(plugin_id.to_string()))?;
        plugin.state = match plugin.state {
            PluginState::Enabled => PluginState::Disabled,
            PluginState::Disabled => PluginState::Enabled,
        };
        Ok(plugin.state)
    }

    /// Remove a plugin from the host registry.
    pub fn unregister(&mut self, plugin_id: &str) -> Result<RegisteredPlugin, HostError> {
        self.plugins
            .remove(plugin_id)
            .ok_or_else(|| HostError::NotFound(plugin_id.to_string()))
    }

    /// Applies a persisted list of disabled plugin IDs (disabling matching plugins).
    pub fn apply_disabled_plugins(&mut self, disabled_ids: &[String]) {
        for (id, pl) in &mut self.plugins {
            if disabled_ids.iter().any(|d| d == id) {
                pl.state = PluginState::Disabled;
            }
        }
    }

    /// Returns sorted IDs of all currently disabled plugins (for settings persistence).
    pub fn disabled_plugin_ids(&self) -> Vec<String> {
        self.plugins
            .values()
            .filter(|p| p.state == PluginState::Disabled)
            .map(|p| p.manifest.id.clone())
            .collect()
    }

    /// Loads all user-installed plugins stored in `plugins_dir`.
    pub fn load_installed_dir(&mut self, plugins_dir: &Path) -> Vec<String> {
        crate::installer::load_installed_plugins(self, plugins_dir)
    }

    /// Validates and installs a plugin from a local file into `plugins_dir`.
    pub fn install_from_file(
        &mut self,
        plugins_dir: &Path,
        source_file: &Path,
        replace_existing: bool,
    ) -> Result<String, HostError> {
        crate::installer::install_plugin_from_file(self, plugins_dir, source_file, replace_existing)
    }

    /// Uninstalls a user-installed plugin from both this host and `plugins_dir`.
    pub fn uninstall_from_dir(
        &mut self,
        plugins_dir: &Path,
        plugin_id: &str,
    ) -> Result<(), HostError> {
        crate::installer::uninstall_plugin_from_dir(self, plugins_dir, plugin_id)
    }

    pub fn get(&self, plugin_id: &str) -> Option<&RegisteredPlugin> {
        self.plugins.get(plugin_id)
    }

    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    pub fn list_plugins(&self) -> Vec<&RegisteredPlugin> {
        self.plugins.values().collect()
    }

    fn enabled_plugins(&self) -> impl Iterator<Item = &RegisteredPlugin> {
        self.plugins
            .values()
            .filter(|p| p.state == PluginState::Enabled)
    }

    /// List all commands contributed by currently enabled plugins.
    pub fn contributed_commands(&self) -> Vec<(String, CommandContribution)> {
        self.enabled_plugins()
            .flat_map(|p| {
                p.manifest
                    .contributions
                    .commands
                    .iter()
                    .cloned()
                    .map(|c| (p.manifest.id.clone(), c))
            })
            .collect()
    }

    /// List all color themes contributed by currently enabled plugins.
    pub fn contributed_themes(&self) -> Vec<(String, ThemeContribution)> {
        self.enabled_plugins()
            .flat_map(|p| {
                p.manifest
                    .contributions
                    .themes
                    .iter()
                    .cloned()
                    .map(|t| (p.manifest.id.clone(), t))
            })
            .collect()
    }

    /// List all LSP servers contributed by currently enabled plugins.
    pub fn contributed_lsp_servers(&self) -> Vec<(String, LspServerSpec)> {
        self.enabled_plugins()
            .flat_map(|p| {
                p.manifest
                    .contributions
                    .lsp_servers
                    .iter()
                    .cloned()
                    .map(|s| (p.manifest.id.clone(), s))
            })
            .collect()
    }

    /// Lookup enabled LSP servers supporting `language`.
    pub fn lsp_servers_for_language(&self, language: &str) -> Vec<&LspServerSpec> {
        self.enabled_plugins()
            .flat_map(|p| p.manifest.contributions.lsp_servers.iter())
            .filter(|spec| {
                spec.languages
                    .iter()
                    .any(|l| l.eq_ignore_ascii_case(language))
            })
            .collect()
    }

    /// List all DAP adapters contributed by currently enabled plugins.
    pub fn contributed_dap_adapters(&self) -> Vec<(String, DapAdapterSpec)> {
        self.enabled_plugins()
            .flat_map(|p| {
                p.manifest
                    .contributions
                    .dap_adapters
                    .iter()
                    .cloned()
                    .map(|d| (p.manifest.id.clone(), d))
            })
            .collect()
    }

    /// List all declarative panels contributed by currently enabled plugins.
    pub fn contributed_panels(&self) -> Vec<(String, PanelContribution)> {
        self.enabled_plugins()
            .flat_map(|p| {
                p.manifest
                    .contributions
                    .panels
                    .iter()
                    .cloned()
                    .map(|panel| (p.manifest.id.clone(), panel))
            })
            .collect()
    }

    /// List all framework integrations contributed by currently enabled plugins.
    pub fn contributed_frameworks(&self) -> Vec<(String, FrameworkContribution)> {
        self.enabled_plugins()
            .flat_map(|p| {
                p.manifest
                    .contributions
                    .frameworks
                    .iter()
                    .cloned()
                    .map(|f| (p.manifest.id.clone(), f))
            })
            .collect()
    }

    /// List all JSON schema bindings contributed by currently enabled plugins.
    pub fn contributed_json_schemas(&self) -> Vec<(String, JsonSchemaContribution)> {
        self.enabled_plugins()
            .flat_map(|p| {
                p.manifest
                    .contributions
                    .json_schemas
                    .iter()
                    .cloned()
                    .map(|s| (p.manifest.id.clone(), s))
            })
            .collect()
    }

    fn preflight_manifest(&self, manifest: &PluginManifest) -> Result<(), HostError> {
        manifest.validate()?;
        if self.plugins.contains_key(&manifest.id) {
            return Err(HostError::AlreadyRegistered(manifest.id.clone()));
        }
        check_api_compatibility(&self.host_api_version, &manifest.api_version).map_err(
            |source| HostError::IncompatibleApi {
                id: manifest.id.clone(),
                source: Box::new(source),
            },
        )?;
        Ok(())
    }

    fn verify_external_exec(&self, manifest: &PluginManifest) -> Result<(), HostError> {
        let program = manifest.entry.as_deref().unwrap_or_default().trim();
        if !manifest.permission_set().allows_exec(program) {
            return Err(HostError::MissingExecCapability {
                id: manifest.id.clone(),
                program: program.to_string(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glcode_plugin_api::{Capability, DeclarativeContributions};

    #[test]
    fn registers_all_builtins_and_aggregates_contributions() {
        let mut host = PluginHost::with_builtins().expect("register builtins");
        assert_eq!(host.len(), 9);

        let go_lsps = host.lsp_servers_for_language("go");
        assert_eq!(go_lsps.len(), 1);
        assert_eq!(go_lsps[0].command, "gopls");

        let php_lsps = host.lsp_servers_for_language("php");
        assert_eq!(php_lsps.len(), 1);
        assert_eq!(php_lsps[0].command, "phpactor");

        assert!(host
            .contributed_panels()
            .iter()
            .any(|(pid, p)| pid == "glcode.tool.docker" && p.title == "Docker"));
        assert!(host
            .contributed_panels()
            .iter()
            .any(|(pid, p)| pid == "glcode.tool.gitlab" && p.title == "GitLab Pipelines"));

        // Toggling disable hides plugin contributions; re-enabling restores them.
        let initial_cmd_count = host.contributed_commands().len();
        assert_eq!(
            host.toggle("glcode.lang.go").unwrap(),
            PluginState::Disabled
        );
        assert!(host.lsp_servers_for_language("go").is_empty());
        assert!(host.contributed_commands().len() < initial_cmd_count);

        assert_eq!(host.toggle("glcode.lang.go").unwrap(), PluginState::Enabled);
        assert_eq!(host.lsp_servers_for_language("go").len(), 1);
        assert_eq!(host.contributed_commands().len(), initial_cmd_count);
    }

    #[test]
    fn manages_wasm_and_external_tiers_in_unified_host() {
        let mut host = PluginHost::default();

        // Valid minimal core wasm module (header + type + func + export + code)
        let minimal_wasm: Vec<u8> = vec![
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + v1
            0x01, 0x05, 0x01, 0x60, 0x00, 0x01, 0x7f, // type 0: () -> i32
            0x03, 0x02, 0x01, 0x00, // func 0: type 0
            0x07, 0x08, 0x01, 0x04, b'p', b'i', b'n', b'g', 0x00, 0x00, // export "ping"
            0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x01, 0x0b, // code: i32.const 1; end
        ];

        let wasm_manifest = PluginManifest {
            id: "community.wasm.ping".to_string(),
            name: "WASM Ping".to_string(),
            version: Version::new(0, 1, 0),
            api_version: Version::new(0, 1, 0),
            tier: PluginTier::Wasm,
            description: "Minimal sandboxed WASM plugin".to_string(),
            author: "Test".to_string(),
            license: "MIT".to_string(),
            entry: Some("ping.wasm".to_string()),
            capabilities: vec![],
            contributions: DeclarativeContributions {
                commands: vec![CommandContribution {
                    id: "wasm.ping".into(),
                    title: "Run WASM Ping".into(),
                    category: "Test".into(),
                    shortcut: None,
                }],
                ..Default::default()
            },
        };

        let info = host
            .register_wasm_plugin(wasm_manifest, &minimal_wasm, &WasmSandboxConfig::default())
            .expect("register wasm plugin");
        assert_eq!(info.exports[0].name, "ping");

        // External plugin without Exec capability must fail
        let bad_ext = PluginManifest {
            id: "community.ext.bad".to_string(),
            name: "Bad External".to_string(),
            version: Version::new(0, 1, 0),
            api_version: Version::new(0, 1, 0),
            tier: PluginTier::ExternalProcess,
            description: String::new(),
            author: String::new(),
            license: "MIT".to_string(),
            entry: Some("my-helper".to_string()),
            capabilities: vec![],
            contributions: DeclarativeContributions::default(),
        };
        assert!(matches!(
            host.register_external_plugin(bad_ext),
            Err(HostError::MissingExecCapability { .. })
        ));

        // External plugin WITH matching Exec capability registers cleanly
        let ok_ext = PluginManifest {
            id: "community.ext.ok".to_string(),
            name: "Good External".to_string(),
            version: Version::new(0, 1, 0),
            api_version: Version::new(0, 1, 0),
            tier: PluginTier::ExternalProcess,
            description: String::new(),
            author: String::new(),
            license: "MIT".to_string(),
            entry: Some("my-helper".to_string()),
            capabilities: vec![Capability::Exec {
                allowed_programs: vec!["my-helper".to_string()],
            }],
            contributions: DeclarativeContributions::default(),
        };
        host.register_external_plugin(ok_ext)
            .expect("register external plugin");
        assert_eq!(host.len(), 2);
    }
}
