pub mod builtins;
pub mod declarative;
pub mod external;
pub mod host;
pub mod installer;
pub mod wasm_sandbox;

pub use builtins::{builtin_plugins, MARKDOWN_PLUGIN_ID};
pub use declarative::{
    load_declarative_plugin, load_declarative_plugin_with_host_api, DeclarativeLoadError,
    LoadedDeclarativePlugin, LoadedJsonSchemaAsset, LoadedKeymapAsset, LoadedSnippetAsset,
    LoadedThemeAsset,
};
pub use external::{
    read_jsonrpc_value, write_jsonrpc_message, ExternalPluginError, ExternalPluginProcess,
    JsonRpcErrorObject, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    MAX_JSONRPC_FRAME_BYTES,
};
pub use host::{HostError, PluginHost, PluginState, RegisteredPlugin};
pub use installer::{
    install_plugin_from_file, load_installed_plugins, load_plugin_from_dir, plugin_dir_name,
    uninstall_plugin_from_dir,
};
pub use wasm_sandbox::{
    validate_wasm_plugin, ProcessOutput, SandboxError, SandboxedHostContext, SandboxedHttpRequest,
    ValidatedWasmPlugin, WasmExportInfo, WasmImportInfo, WasmMemoryInfo, WasmSandboxConfig,
};

/// Crate version string.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
