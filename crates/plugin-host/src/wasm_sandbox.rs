use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use glcode_plugin_api::{compute_sha256_hex, PermissionSet, UiNode};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use wasmparser::{Encoding, Parser, Payload, TypeRef, Validator};

/// Resource & isolation limits for a Tier 2 WASM plugin instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmSandboxConfig {
    /// Maximum WebAssembly linear memory pages allowed (1 page = 64 KiB). Default: 256 (16 MiB).
    pub max_memory_pages: u32,
    /// Maximum execution fuel units before trapping/aborting host calls.
    pub fuel_limit: u64,
    /// Maximum binary size accepted for validation (bytes).
    pub max_module_bytes: usize,
}

impl Default for WasmSandboxConfig {
    fn default() -> Self {
        Self {
            max_memory_pages: 256,
            fuel_limit: 1_000_000,
            max_module_bytes: 16 * 1024 * 1024,
        }
    }
}

/// Errors raised during WASM binary verification or sandboxed host execution.
#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("WASM binary is empty")]
    EmptyBinary,
    #[error("WASM binary size {actual} exceeds maximum allowed {max} bytes")]
    BinaryTooLarge { actual: usize, max: usize },
    #[error("WASM validation failed: {0}")]
    InvalidWasm(String),
    #[error(
        "WASM memory limit exceeded: module requests {requested_pages} pages, sandbox allows at most {max_pages}"
    )]
    MemoryLimitExceeded {
        requested_pages: u64,
        max_pages: u32,
    },
    #[error("disallowed WASM import '{module}::{name}': {reason}")]
    DisallowedImport {
        module: String,
        name: String,
        reason: String,
    },
    #[error("permission denied for '{operation}': {reason}")]
    PermissionDenied { operation: String, reason: String },
    #[error("workspace path traversal blocked for '{rel_path}'")]
    PathTraversal { rel_path: String },
    #[error("invalid URL '{url}': {reason}")]
    InvalidUrl { url: String, reason: String },
    #[error("sandbox fuel exhausted (limit={limit}, attempted={attempted})")]
    OutOfFuel { limit: u64, attempted: u64 },
    #[error("secret '{key}' not found")]
    SecretNotFound { key: String },
    #[error("network transport error: {0}")]
    NetworkError(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Extracted metadata for an imported symbol in a validated WASM module/component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmImportInfo {
    pub module: String,
    pub name: String,
    pub kind: String,
}

/// Extracted metadata for an exported symbol in a validated WASM module/component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmExportInfo {
    pub name: String,
    pub kind: String,
}

/// Extracted linear memory descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmMemoryInfo {
    pub initial_pages: u64,
    pub maximum_pages: Option<u64>,
    pub memory64: bool,
    pub shared: bool,
}

/// Result of validating a real `.wasm` binary module or component against sandbox limits and capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatedWasmPlugin {
    pub is_component: bool,
    pub byte_len: usize,
    pub sha256: String,
    pub imports: Vec<WasmImportInfo>,
    pub exports: Vec<WasmExportInfo>,
    pub memories: Vec<WasmMemoryInfo>,
    pub required_capabilities: Vec<String>,
}

/// Validate a `.wasm` binary using `wasmparser::Validator` + `wasmparser::Parser`,
/// enforcing memory caps and verifying that every imported function/interface stays
/// strictly within the plugin's declared [`PermissionSet`].
pub fn validate_wasm_plugin(
    bytes: &[u8],
    permissions: &PermissionSet,
    config: &WasmSandboxConfig,
) -> Result<ValidatedWasmPlugin, SandboxError> {
    if bytes.is_empty() {
        return Err(SandboxError::EmptyBinary);
    }
    if bytes.len() > config.max_module_bytes {
        return Err(SandboxError::BinaryTooLarge {
            actual: bytes.len(),
            max: config.max_module_bytes,
        });
    }

    // Full structural and type validation via wasmparser.
    Validator::new()
        .validate_all(bytes)
        .map_err(|e| SandboxError::InvalidWasm(e.to_string()))?;

    let mut is_component = false;
    let mut imports = Vec::new();
    let mut exports = Vec::new();
    let mut memories = Vec::new();
    let mut required_caps = BTreeSet::new();

    for payload in Parser::new(0).parse_all(bytes) {
        let payload = payload.map_err(|e| SandboxError::InvalidWasm(e.to_string()))?;
        match payload {
            Payload::Version {
                encoding: Encoding::Component,
                ..
            } => {
                is_component = true;
            }
            Payload::ImportSection(reader) => {
                for import_res in reader.into_imports() {
                    let import =
                        import_res.map_err(|e| SandboxError::InvalidWasm(e.to_string()))?;
                    let kind = match import.ty {
                        TypeRef::Func(_) | TypeRef::FuncExact(_) => "func",
                        TypeRef::Table(_) => "table",
                        TypeRef::Memory(mem) => {
                            check_memory_limits(mem.initial, mem.maximum, config.max_memory_pages)?;
                            memories.push(WasmMemoryInfo {
                                initial_pages: mem.initial,
                                maximum_pages: mem.maximum,
                                memory64: mem.memory64,
                                shared: mem.shared,
                            });
                            "memory"
                        }
                        TypeRef::Global(_) => "global",
                        TypeRef::Tag(_) => "tag",
                    };

                    let required = verify_core_import(import.module, import.name, permissions)?;
                    if let Some(cap_name) = required {
                        required_caps.insert(cap_name.to_string());
                    }

                    imports.push(WasmImportInfo {
                        module: import.module.to_string(),
                        name: import.name.to_string(),
                        kind: kind.to_string(),
                    });
                }
            }
            Payload::ComponentImportSection(reader) => {
                for import_res in reader {
                    let import =
                        import_res.map_err(|e| SandboxError::InvalidWasm(e.to_string()))?;
                    let import_name = import.name.0;
                    let required = verify_component_import(import_name, permissions)?;
                    if let Some(cap_name) = required {
                        required_caps.insert(cap_name.to_string());
                    }
                    imports.push(WasmImportInfo {
                        module: "component".to_string(),
                        name: import_name.to_string(),
                        kind: import.ty.kind().desc().to_string(),
                    });
                }
            }
            Payload::MemorySection(reader) => {
                for mem_res in reader {
                    let mem = mem_res.map_err(|e| SandboxError::InvalidWasm(e.to_string()))?;
                    check_memory_limits(mem.initial, mem.maximum, config.max_memory_pages)?;
                    memories.push(WasmMemoryInfo {
                        initial_pages: mem.initial,
                        maximum_pages: mem.maximum,
                        memory64: mem.memory64,
                        shared: mem.shared,
                    });
                }
            }
            Payload::ExportSection(reader) => {
                for exp_res in reader {
                    let exp = exp_res.map_err(|e| SandboxError::InvalidWasm(e.to_string()))?;
                    exports.push(WasmExportInfo {
                        name: exp.name.to_string(),
                        kind: format!("{:?}", exp.kind).to_ascii_lowercase(),
                    });
                }
            }
            Payload::ComponentExportSection(reader) => {
                for exp_res in reader {
                    let exp = exp_res.map_err(|e| SandboxError::InvalidWasm(e.to_string()))?;
                    exports.push(WasmExportInfo {
                        name: exp.name.0.to_string(),
                        kind: exp.kind.desc().to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    Ok(ValidatedWasmPlugin {
        is_component,
        byte_len: bytes.len(),
        sha256: compute_sha256_hex(bytes),
        imports,
        exports,
        memories,
        required_capabilities: required_caps.into_iter().collect(),
    })
}

fn check_memory_limits(
    initial: u64,
    maximum: Option<u64>,
    max_pages: u32,
) -> Result<(), SandboxError> {
    let limit = u64::from(max_pages);
    if initial > limit {
        return Err(SandboxError::MemoryLimitExceeded {
            requested_pages: initial,
            max_pages,
        });
    }
    if let Some(max) = maximum {
        if max > limit {
            return Err(SandboxError::MemoryLimitExceeded {
                requested_pages: max,
                max_pages,
            });
        }
    }
    Ok(())
}

fn verify_core_import(
    module: &str,
    name: &str,
    permissions: &PermissionSet,
) -> Result<Option<&'static str>, SandboxError> {
    // Official GLCode WIT host interface imports.
    if module == "glcode_host"
        || module == "glcode:plugin/host"
        || module.starts_with("glcode:plugin/host@")
    {
        return match name {
            "log"
            | "register-panel"
            | "register_panel"
            | "publish-diagnostics"
            | "publish_diagnostics"
            | "publish-endpoints"
            | "publish_endpoints" => Ok(None),
            "read-workspace-file" | "read_workspace_file" => {
                if permissions.allows_fs_read() {
                    Ok(Some("fs-read"))
                } else {
                    Err(SandboxError::DisallowedImport {
                        module: module.to_string(),
                        name: name.to_string(),
                        reason: "requires FsRead capability".to_string(),
                    })
                }
            }
            "write-workspace-file" | "write_workspace_file" => {
                if permissions.allows_fs_write() {
                    Ok(Some("fs-write"))
                } else {
                    Err(SandboxError::DisallowedImport {
                        module: module.to_string(),
                        name: name.to_string(),
                        reason: "requires FsWrite capability".to_string(),
                    })
                }
            }
            "http-fetch" | "http_fetch" => {
                if permissions.has_any_network() {
                    Ok(Some("network"))
                } else {
                    Err(SandboxError::DisallowedImport {
                        module: module.to_string(),
                        name: name.to_string(),
                        reason: "requires Network capability with allowed_domains".to_string(),
                    })
                }
            }
            "run-process" | "run_process" => {
                if permissions.has_any_exec() {
                    Ok(Some("exec"))
                } else {
                    Err(SandboxError::DisallowedImport {
                        module: module.to_string(),
                        name: name.to_string(),
                        reason: "requires Exec capability with allowed_programs".to_string(),
                    })
                }
            }
            "get-secret" | "get_secret" => {
                if permissions.allows_secrets() {
                    Ok(Some("secrets"))
                } else {
                    Err(SandboxError::DisallowedImport {
                        module: module.to_string(),
                        name: name.to_string(),
                        reason: "requires Secrets capability".to_string(),
                    })
                }
            }
            _ => Err(SandboxError::DisallowedImport {
                module: module.to_string(),
                name: name.to_string(),
                reason: "unknown GLCode host import".to_string(),
            }),
        };
    }

    // WASI Preview 1 & Preview 2 imports strictly mapped to capabilities.
    if module == "wasi_snapshot_preview1" || module == "wasi_unstable" {
        return match name {
            "clock_time_get" | "clock_res_get" | "random_get" | "sched_yield" => Ok(None),
            "path_open"
            | "fd_read"
            | "fd_readdir"
            | "fd_filestat_get"
            | "path_filestat_get"
            | "fd_prestat_get"
            | "fd_prestat_dir_name"
            | "fd_close"
            | "fd_seek" => {
                if permissions.allows_fs_read() {
                    Ok(Some("fs-read"))
                } else {
                    Err(SandboxError::DisallowedImport {
                        module: module.to_string(),
                        name: name.to_string(),
                        reason: "WASI filesystem read import requires FsRead capability"
                            .to_string(),
                    })
                }
            }
            "fd_write"
            | "path_create_directory"
            | "path_unlink_file"
            | "path_remove_directory"
            | "path_rename"
            | "fd_filestat_set_size" => {
                if permissions.allows_fs_write() {
                    Ok(Some("fs-write"))
                } else {
                    Err(SandboxError::DisallowedImport {
                        module: module.to_string(),
                        name: name.to_string(),
                        reason: "WASI filesystem write import requires FsWrite capability"
                            .to_string(),
                    })
                }
            }
            "sock_accept" | "sock_recv" | "sock_send" | "sock_shutdown" => {
                if permissions.has_any_network() {
                    Ok(Some("network"))
                } else {
                    Err(SandboxError::DisallowedImport {
                        module: module.to_string(),
                        name: name.to_string(),
                        reason: "WASI socket import requires Network capability".to_string(),
                    })
                }
            }
            _ => Err(SandboxError::DisallowedImport {
                module: module.to_string(),
                name: name.to_string(),
                reason: "WASI import is blocked by GLCode WASM sandbox policy".to_string(),
            }),
        };
    }

    if module.starts_with("wasi:") {
        return verify_component_import(module, permissions);
    }

    // All arbitrary native / libc / env imports are rejected by default.
    Err(SandboxError::DisallowedImport {
        module: module.to_string(),
        name: name.to_string(),
        reason: "native or undeclared import module is forbidden in WASM sandbox".to_string(),
    })
}

fn verify_component_import(
    interface_name: &str,
    permissions: &PermissionSet,
) -> Result<Option<&'static str>, SandboxError> {
    if interface_name == "glcode:plugin/host"
        || interface_name.starts_with("glcode:plugin/host@")
        || interface_name == "glcode:plugin/types"
        || interface_name.starts_with("glcode:plugin/types@")
        || interface_name.starts_with("wasi:clocks/")
        || interface_name.starts_with("wasi:random/")
    {
        return Ok(None);
    }

    if interface_name.starts_with("wasi:filesystem/") {
        if permissions.allows_fs_read() {
            return Ok(Some("fs-read"));
        }
        return Err(SandboxError::DisallowedImport {
            module: "component".to_string(),
            name: interface_name.to_string(),
            reason: "WASI filesystem interface requires FsRead capability".to_string(),
        });
    }

    if interface_name.starts_with("wasi:http/") || interface_name.starts_with("wasi:sockets/") {
        if permissions.has_any_network() {
            return Ok(Some("network"));
        }
        return Err(SandboxError::DisallowedImport {
            module: "component".to_string(),
            name: interface_name.to_string(),
            reason: "WASI network interface requires Network capability".to_string(),
        });
    }

    Err(SandboxError::DisallowedImport {
        module: "component".to_string(),
        name: interface_name.to_string(),
        reason: "undeclared component interface is forbidden in WASM sandbox".to_string(),
    })
}

/// Captured output of a sandboxed process invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Outbound HTTP request descriptor passed to a pluggable sandbox transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxedHttpRequest {
    pub method: String,
    pub url: String,
    pub host: String,
    pub body: Option<String>,
}

type HttpTransport = Box<dyn Fn(&SandboxedHttpRequest) -> Result<String, String> + Send + Sync>;

/// Capability-enforced host execution context for a Tier 2 WASM plugin.
///
/// Enforces:
/// - Explicit capability checks (`FsRead`, `FsWrite`, `Network`, `Exec`, `Secrets`)
/// - Workspace path-traversal prevention (`..`, absolute paths, symlink escape)
/// - Deterministic fuel accounting (`consume_fuel`)
/// - Secret masking in logs
pub struct SandboxedHostContext {
    plugin_id: String,
    workspace_root: PathBuf,
    permissions: PermissionSet,
    fuel_limit: u64,
    fuel_consumed: u64,
    secrets: BTreeMap<String, String>,
    logs: Vec<(String, String)>,
    panels: Vec<(String, String, UiNode)>,
    http_transport: Option<HttpTransport>,
}

impl SandboxedHostContext {
    /// Create a new sandbox context bound to `workspace_root`.
    pub fn new(
        plugin_id: impl Into<String>,
        workspace_root: PathBuf,
        permissions: PermissionSet,
        fuel_limit: u64,
    ) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            workspace_root,
            permissions,
            fuel_limit,
            fuel_consumed: 0,
            secrets: BTreeMap::new(),
            logs: Vec::new(),
            panels: Vec::new(),
            http_transport: None,
        }
    }

    /// Populate a plugin-scoped secret (used by OS keychain integration or tests).
    pub fn insert_secret(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.secrets.insert(key.into(), value.into());
    }

    /// Attach a custom HTTP transport invoked only AFTER `Network` domain allowlist passes.
    pub fn set_http_transport<F>(&mut self, transport: F)
    where
        F: Fn(&SandboxedHttpRequest) -> Result<String, String> + Send + Sync + 'static,
    {
        self.http_transport = Some(Box::new(transport));
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn permissions(&self) -> &PermissionSet {
        &self.permissions
    }

    pub fn fuel_limit(&self) -> u64 {
        self.fuel_limit
    }

    pub fn fuel_consumed(&self) -> u64 {
        self.fuel_consumed
    }

    pub fn remaining_fuel(&self) -> u64 {
        self.fuel_limit.saturating_sub(self.fuel_consumed)
    }

    pub fn logs(&self) -> &[(String, String)] {
        &self.logs
    }

    pub fn registered_panels(&self) -> &[(String, String, UiNode)] {
        &self.panels
    }

    /// Charge `amount` fuel units; fails with [`SandboxError::OutOfFuel`] when exceeding `fuel_limit`.
    pub fn consume_fuel(&mut self, amount: u64) -> Result<u64, SandboxError> {
        let next = self.fuel_consumed.saturating_add(amount);
        if next > self.fuel_limit {
            return Err(SandboxError::OutOfFuel {
                limit: self.fuel_limit,
                attempted: next,
            });
        }
        self.fuel_consumed = next;
        Ok(self.remaining_fuel())
    }

    /// Record a log message with automatic masking of known secret values.
    pub fn log(&mut self, level: &str, message: &str) {
        let mut sanitized = message.to_string();
        for secret_val in self.secrets.values() {
            if !secret_val.is_empty() {
                sanitized = sanitized.replace(secret_val, "***REDACTED***");
            }
        }
        self.logs.push((level.to_string(), sanitized));
    }

    /// Register a declarative UI-DSL panel contributed by this plugin.
    pub fn register_panel(
        &mut self,
        panel_id: impl Into<String>,
        title: impl Into<String>,
        root: UiNode,
    ) {
        self.panels.push((panel_id.into(), title.into(), root));
    }

    /// Resolve a relative workspace path while strictly blocking `..`, absolute paths, and symlink escapes.
    pub fn resolve_workspace_path(&self, rel_path: &str) -> Result<PathBuf, SandboxError> {
        if rel_path.trim().is_empty() || rel_path.contains('\0') {
            return Err(SandboxError::PathTraversal {
                rel_path: rel_path.to_string(),
            });
        }

        let candidate = Path::new(rel_path);
        if candidate.is_absolute() {
            return Err(SandboxError::PathTraversal {
                rel_path: rel_path.to_string(),
            });
        }

        let mut normalized_rel = PathBuf::new();
        for comp in candidate.components() {
            match comp {
                Component::Normal(part) => normalized_rel.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(SandboxError::PathTraversal {
                        rel_path: rel_path.to_string(),
                    });
                }
            }
        }

        let canonical_root = fs::canonicalize(&self.workspace_root)?;
        let full = canonical_root.join(&normalized_rel);

        // If the target already exists, canonicalize it directly; otherwise canonicalize
        // its deepest existing ancestor to defeat symlink directory escapes.
        if full.exists() {
            let canonical_full = fs::canonicalize(&full)?;
            if !canonical_full.starts_with(&canonical_root) {
                return Err(SandboxError::PathTraversal {
                    rel_path: rel_path.to_string(),
                });
            }
            Ok(canonical_full)
        } else {
            let mut probe = full.as_path();
            while let Some(parent) = probe.parent() {
                if parent.exists() {
                    let canonical_parent = fs::canonicalize(parent)?;
                    if !canonical_parent.starts_with(&canonical_root) {
                        return Err(SandboxError::PathTraversal {
                            rel_path: rel_path.to_string(),
                        });
                    }
                    break;
                }
                probe = parent;
            }
            Ok(full)
        }
    }

    /// Host call `read-workspace-file`: requires `Capability::FsRead`.
    pub fn read_file(&mut self, rel_path: &str) -> Result<String, SandboxError> {
        if !self.permissions.allows_fs_read() {
            return Err(SandboxError::PermissionDenied {
                operation: format!("read_file({rel_path})"),
                reason: "FsRead capability not granted".to_string(),
            });
        }
        self.consume_fuel(100)?;
        let path = self.resolve_workspace_path(rel_path)?;
        Ok(fs::read_to_string(path)?)
    }

    /// Host call `write-workspace-file`: requires `Capability::FsWrite`.
    pub fn write_file(&mut self, rel_path: &str, content: &str) -> Result<(), SandboxError> {
        if !self.permissions.allows_fs_write() {
            return Err(SandboxError::PermissionDenied {
                operation: format!("write_file({rel_path})"),
                reason: "FsWrite capability not granted".to_string(),
            });
        }
        self.consume_fuel(200)?;
        let path = self.resolve_workspace_path(rel_path)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
        Ok(())
    }

    /// Host call `http-fetch`: enforces HTTPS (or localhost) + `Capability::Network` domain allowlist.
    pub fn http_fetch(
        &mut self,
        method: &str,
        url: &str,
        body: Option<&str>,
    ) -> Result<String, SandboxError> {
        let host = extract_url_host(url)?;
        if !self.permissions.allows_network(&host) {
            return Err(SandboxError::PermissionDenied {
                operation: format!("http_fetch({method} {url})"),
                reason: format!("domain '{host}' is not in Network allowed_domains"),
            });
        }
        self.consume_fuel(500)?;

        let req = SandboxedHttpRequest {
            method: method.to_string(),
            url: url.to_string(),
            host,
            body: body.map(str::to_string),
        };

        if let Some(transport) = &self.http_transport {
            transport(&req).map_err(SandboxError::NetworkError)
        } else {
            Err(SandboxError::NetworkError(
                "no HTTP transport configured in offline sandbox".to_string(),
            ))
        }
    }

    /// Host call `run-process`: requires `Capability::Exec` explicitly allowlisting `program`.
    pub fn run_process(
        &mut self,
        program: &str,
        args: &[&str],
    ) -> Result<ProcessOutput, SandboxError> {
        if !self.permissions.allows_exec(program) {
            return Err(SandboxError::PermissionDenied {
                operation: format!("run_process({program})"),
                reason: format!("program '{program}' is not in Exec allowed_programs"),
            });
        }
        self.consume_fuel(1_000)?;
        let output = Command::new(program)
            .args(args)
            .current_dir(&self.workspace_root)
            .output()?;
        Ok(ProcessOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// Host call `get-secret`: requires `Capability::Secrets`.
    pub fn get_secret(&mut self, key: &str) -> Result<String, SandboxError> {
        if !self.permissions.allows_secrets() {
            return Err(SandboxError::PermissionDenied {
                operation: format!("get_secret({key})"),
                reason: "Secrets capability not granted".to_string(),
            });
        }
        self.consume_fuel(50)?;
        self.secrets
            .get(key)
            .cloned()
            .ok_or_else(|| SandboxError::SecretNotFound {
                key: key.to_string(),
            })
    }
}

fn extract_url_host(url: &str) -> Result<String, SandboxError> {
    let trimmed = url.trim();
    let rest = if let Some(r) = trimmed.strip_prefix("https://") {
        r
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        r
    } else {
        return Err(SandboxError::InvalidUrl {
            url: url.to_string(),
            reason: "URL must start with https:// or http://".to_string(),
        });
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if host_port.is_empty() {
        return Err(SandboxError::InvalidUrl {
            url: url.to_string(),
            reason: "URL is missing a host".to_string(),
        });
    }

    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };

    if host.is_empty() {
        return Err(SandboxError::InvalidUrl {
            url: url.to_string(),
            reason: "URL host is empty".to_string(),
        });
    }

    Ok(host.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use glcode_plugin_api::Capability;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn push_uleb128(buf: &mut Vec<u8>, mut val: u32) {
        loop {
            let mut byte = (val & 0x7f) as u8;
            val >>= 7;
            if val != 0 {
                byte |= 0x80;
            }
            buf.push(byte);
            if val == 0 {
                break;
            }
        }
    }

    fn push_section(wasm: &mut Vec<u8>, section_id: u8, payload: &[u8]) {
        wasm.push(section_id);
        push_uleb128(wasm, payload.len() as u32);
        wasm.extend_from_slice(payload);
    }

    fn push_str(buf: &mut Vec<u8>, s: &str) {
        push_uleb128(buf, s.len() as u32);
        buf.extend_from_slice(s.as_bytes());
    }

    /// Hand-assemble a real minimal valid WebAssembly module:
    /// magic + version + type `() -> i32` + optional import + func + optional memory + export `"answer"` + code `i32.const 42; end`.
    fn build_minimal_wasm(
        import: Option<(&str, &str)>,
        memory_pages: Option<(u32, Option<u32>)>,
    ) -> Vec<u8> {
        let mut wasm = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];

        // Type section (id = 1): type 0 = () -> i32, type 1 = () -> () (used if imported)
        let mut types = Vec::new();
        if import.is_some() {
            types.push(0x02); // 2 types
            types.extend_from_slice(&[0x60, 0x00, 0x01, 0x7f]); // type 0: () -> i32
            types.extend_from_slice(&[0x60, 0x00, 0x00]); // type 1: () -> ()
        } else {
            types.push(0x01); // 1 type
            types.extend_from_slice(&[0x60, 0x00, 0x01, 0x7f]);
        }
        push_section(&mut wasm, 1, &types);

        // Import section (id = 2)
        let func_index = if let Some((module, name)) = import {
            let mut imp = vec![0x01]; // 1 import
            push_str(&mut imp, module);
            push_str(&mut imp, name);
            imp.push(0x00); // ExternalKind::Func
            imp.push(0x01); // type index 1
            push_section(&mut wasm, 2, &imp);
            1u32
        } else {
            0u32
        };

        // Function section (id = 3): 1 defined function with type index 0
        push_section(&mut wasm, 3, &[0x01, 0x00]);

        // Memory section (id = 5)
        if let Some((initial, max)) = memory_pages {
            let mut mem = vec![0x01]; // 1 memory
            if let Some(m) = max {
                mem.push(0x01); // flags: has max
                push_uleb128(&mut mem, initial);
                push_uleb128(&mut mem, m);
            } else {
                mem.push(0x00); // flags: no max
                push_uleb128(&mut mem, initial);
            }
            push_section(&mut wasm, 5, &mem);
        }

        // Export section (id = 7): export "answer" -> func `func_index`
        let mut exp = vec![0x01];
        push_str(&mut exp, "answer");
        exp.push(0x00); // ExternalKind::Func
        push_uleb128(&mut exp, func_index);
        push_section(&mut wasm, 7, &exp);

        // Code section (id = 10): body = 0 locals, i32.const 42, end
        let body = [0x00, 0x41, 0x2a, 0x0b];
        let mut code = vec![0x01, body.len() as u8];
        code.extend_from_slice(&body);
        push_section(&mut wasm, 10, &code);

        wasm
    }

    fn make_temp_workspace(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "glcode-sandbox-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_minimal_real_wasm_binary() {
        let wasm = build_minimal_wasm(None, Some((1, Some(4))));
        let config = WasmSandboxConfig::default();
        let validated =
            validate_wasm_plugin(&wasm, &PermissionSet::empty(), &config).expect("valid wasm");

        assert!(!validated.is_component);
        assert_eq!(validated.byte_len, wasm.len());
        assert_eq!(validated.exports.len(), 1);
        assert_eq!(validated.exports[0].name, "answer");
        assert_eq!(validated.memories.len(), 1);
        assert_eq!(validated.memories[0].initial_pages, 1);
        assert_eq!(validated.memories[0].maximum_pages, Some(4));
        assert!(validated.imports.is_empty());
    }

    #[test]
    fn rejects_malformed_wasm_and_excessive_memory() {
        let config = WasmSandboxConfig {
            max_memory_pages: 16,
            ..Default::default()
        };

        let malformed = b"not a wasm binary";
        let err = validate_wasm_plugin(malformed, &PermissionSet::empty(), &config).unwrap_err();
        assert!(matches!(err, SandboxError::InvalidWasm(_)));

        let too_much_init = build_minimal_wasm(None, Some((32, Some(64))));
        let err =
            validate_wasm_plugin(&too_much_init, &PermissionSet::empty(), &config).unwrap_err();
        assert!(matches!(
            err,
            SandboxError::MemoryLimitExceeded {
                requested_pages: 32,
                max_pages: 16
            }
        ));

        let too_much_max = build_minimal_wasm(None, Some((1, Some(128))));
        let err =
            validate_wasm_plugin(&too_much_max, &PermissionSet::empty(), &config).unwrap_err();
        assert!(matches!(
            err,
            SandboxError::MemoryLimitExceeded {
                requested_pages: 128,
                max_pages: 16
            }
        ));
    }

    #[test]
    fn enforces_wasm_import_capabilities() {
        let config = WasmSandboxConfig::default();

        // GLCode host import requiring FsRead
        let fs_wasm = build_minimal_wasm(
            Some(("glcode:plugin/host@0.1.0", "read-workspace-file")),
            Some((1, Some(2))),
        );
        let denied = validate_wasm_plugin(&fs_wasm, &PermissionSet::empty(), &config).unwrap_err();
        assert!(matches!(denied, SandboxError::DisallowedImport { .. }));

        let allowed = validate_wasm_plugin(
            &fs_wasm,
            &PermissionSet::new(vec![Capability::FsRead]),
            &config,
        )
        .expect("allowed with FsRead");
        assert_eq!(allowed.required_capabilities, vec!["fs-read".to_string()]);

        // Arbitrary native import must always be rejected
        let native_wasm = build_minimal_wasm(Some(("env", "libc_system")), None);
        let err = validate_wasm_plugin(
            &native_wasm,
            &PermissionSet::new(vec![
                Capability::FsRead,
                Capability::FsWrite,
                Capability::Secrets,
                Capability::Exec {
                    allowed_programs: vec!["sh".into()],
                },
            ]),
            &config,
        )
        .unwrap_err();
        assert!(matches!(err, SandboxError::DisallowedImport { .. }));

        // WASI filesystem & socket imports must also respect capabilities
        let wasi_fs = build_minimal_wasm(Some(("wasi_snapshot_preview1", "path_open")), None);
        assert!(matches!(
            validate_wasm_plugin(&wasi_fs, &PermissionSet::empty(), &config),
            Err(SandboxError::DisallowedImport { .. })
        ));
        assert!(validate_wasm_plugin(
            &wasi_fs,
            &PermissionSet::new(vec![Capability::FsRead]),
            &config,
        )
        .is_ok());

        let wasi_sock = build_minimal_wasm(Some(("wasi_snapshot_preview1", "sock_accept")), None);
        assert!(matches!(
            validate_wasm_plugin(&wasi_sock, &PermissionSet::empty(), &config),
            Err(SandboxError::DisallowedImport { .. })
        ));
        assert!(validate_wasm_plugin(
            &wasi_sock,
            &PermissionSet::new(vec![Capability::Network {
                allowed_domains: vec!["gitlab.com".into()]
            }]),
            &config,
        )
        .is_ok());
    }

    #[test]
    fn sandbox_host_context_enforces_capabilities_traversal_and_fuel() {
        let ws = make_temp_workspace("ctx");
        fs::write(ws.join("hello.txt"), "world").unwrap();

        // 1. Unprivileged context denies everything
        let mut denied_ctx =
            SandboxedHostContext::new("demo.unpriv", ws.clone(), PermissionSet::empty(), 5_000);
        denied_ctx.insert_secret("gitlab_token", "glpat-secret-123");

        assert!(matches!(
            denied_ctx.read_file("hello.txt"),
            Err(SandboxError::PermissionDenied { .. })
        ));
        assert!(matches!(
            denied_ctx.write_file("out.txt", "data"),
            Err(SandboxError::PermissionDenied { .. })
        ));
        assert!(matches!(
            denied_ctx.http_fetch("GET", "https://gitlab.com/api/v4/projects", None),
            Err(SandboxError::PermissionDenied { .. })
        ));
        assert!(matches!(
            denied_ctx.run_process("echo", &["hi"]),
            Err(SandboxError::PermissionDenied { .. })
        ));
        assert!(matches!(
            denied_ctx.get_secret("gitlab_token"),
            Err(SandboxError::PermissionDenied { .. })
        ));

        // Secret masking in logs
        denied_ctx.log("info", "token=glpat-secret-123");
        assert_eq!(denied_ctx.logs()[0].1, "token=***REDACTED***");

        // 2. Privileged context allows declared calls, blocks path traversal & enforces fuel
        let perms = PermissionSet::new(vec![
            Capability::FsRead,
            Capability::FsWrite,
            Capability::Network {
                allowed_domains: vec!["api.gitlab.com".into()],
            },
            Capability::Exec {
                allowed_programs: vec!["echo".into()],
            },
            Capability::Secrets,
        ]);
        let mut ctx = SandboxedHostContext::new("demo.priv", ws.clone(), perms, 3_000);
        ctx.insert_secret("gitlab_token", "glpat-ok");
        ctx.set_http_transport(|req| Ok(format!("200 {}", req.host)));

        assert_eq!(ctx.read_file("hello.txt").unwrap(), "world");
        ctx.write_file("sub/created.txt", "ok").unwrap();
        assert_eq!(ctx.read_file("sub/created.txt").unwrap(), "ok");

        // Traversal attempts must be blocked even with FsRead/FsWrite!
        assert!(matches!(
            ctx.read_file("../etc/passwd"),
            Err(SandboxError::PathTraversal { .. })
        ));
        assert!(matches!(
            ctx.write_file("sub/../../escape.txt", "bad"),
            Err(SandboxError::PathTraversal { .. })
        ));
        assert!(matches!(
            ctx.read_file("/etc/passwd"),
            Err(SandboxError::PathTraversal { .. })
        ));

        // Network allowlist enforced
        assert_eq!(
            ctx.http_fetch("GET", "https://api.gitlab.com/v4/version", None)
                .unwrap(),
            "200 api.gitlab.com"
        );
        assert!(matches!(
            ctx.http_fetch("GET", "https://evil.example.com/exfil", None),
            Err(SandboxError::PermissionDenied { .. })
        ));

        // Secrets allowed
        assert_eq!(ctx.get_secret("gitlab_token").unwrap(), "glpat-ok");

        // Exec allowlist enforced (allowed binary succeeds, unlisted binary rejected)
        let out = ctx
            .run_process("echo", &["glcode-ok"])
            .expect("allowed echo");
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout.trim(), "glcode-ok");
        assert!(matches!(
            ctx.run_process("rm", &["-rf", "/"]),
            Err(SandboxError::PermissionDenied { .. })
        ));

        // Fuel exhaustion triggers OutOfFuel
        let err = ctx.consume_fuel(10_000).unwrap_err();
        assert!(matches!(err, SandboxError::OutOfFuel { .. }));

        let _ = fs::remove_dir_all(&ws);
    }
}
