pub mod capabilities;
pub mod manifest;
pub mod registry;
pub mod ui_dsl;
pub mod versioning;

/// Embedded WebAssembly Component Model WIT definition (`wit/glcode-plugin.wit`).
pub const WIT_INTERFACE: &str = include_str!("../wit/glcode-plugin.wit");

pub use capabilities::{Capability, CapabilityPrompt, PermissionSet, RiskLevel};
pub use manifest::{
    CommandContribution, DapAdapterSpec, DapTransport, DeclarativeContributions,
    FrameworkContribution, GrammarContribution, JsonSchemaContribution, KeymapContribution,
    LspServerSpec, ManifestError, PanelContribution, PanelLocation, PluginManifest, PluginTier,
    ProjectTemplateContribution, SnippetContribution, ThemeContribution, ThemeVariant,
};
pub use registry::{
    compute_sha256_hex, verify_package_sha256, RegistryError, RegistryIndex, RegistryPluginEntry,
};
pub use ui_dsl::{BadgeTone, ButtonStyle, KeyValueEntry, ListItem, TreeItem, UiNode};
pub use versioning::{
    check_api_compatibility, current_api_version, ApiCompatibility, ApiVersionError,
    CURRENT_API_VERSION, SUPPORTED_PREVIOUS_MAJORS,
};

/// Crate version string.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_wit_interface_matches_api_version() {
        assert!(WIT_INTERFACE.contains("package glcode:plugin@0.1.0;"));
        assert!(WIT_INTERFACE.contains("world glcode-extension"));
        assert!(WIT_INTERFACE.contains("interface host"));
        assert!(WIT_INTERFACE.contains("interface endpoints-provider"));
    }
}
