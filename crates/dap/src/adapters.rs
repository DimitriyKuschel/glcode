//! Built-in debug adapter registry and Docker/remote path mapping.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Note on Xdebug and Swoole/OpenSwoole coroutines.
pub const SWOOLE_XDEBUG_NOTE: &str = "Xdebug has known incompatibilities with Swoole/OpenSwoole coroutines. \
Run Swoole with coroutine hooks disabled (e.g. SWOOLE_HOOK_FLAGS=0 / enable_coroutine=false) when stepping with Xdebug 3, \
or use a Swoole-aware debugger when debugging concurrent coroutines.";

/// Supported built-in debug adapter backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DebugAdapterKind {
    /// Go debugger (`dlv dap`).
    Delve,
    /// Rust / C / C++ debugger (`codelldb` or `lldb-dap`).
    CodeLldb,
    /// Python debugger (`python3 -m debugpy.adapter`).
    DebugPy,
    /// Node.js and browser JavaScript/TypeScript debugger (`js-debug`).
    JsDebug,
    /// PHP Xdebug 3 adapter with incoming listener and Docker path mapping.
    Xdebug,
    /// Java JDWP debug adapter (`java-debug`).
    JavaDebug,
}

/// How GLCode connects to a debug adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransportMode {
    /// Spawn adapter child process and speak DAP over stdio.
    Stdio,
    /// Connect to an adapter listening on a TCP host:port.
    TcpConnect { host: String, port: u16 },
    /// Listen on a local TCP host:port for incoming connections (Xdebug 3 / reverse attach).
    TcpListen { host: String, port: u16 },
}

/// Bidirectional path translation entry between host workspace and remote/container filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathMapping {
    pub local_root: PathBuf,
    pub remote_root: String,
}

impl PathMapping {
    pub fn new(local_root: impl Into<PathBuf>, remote_root: impl Into<String>) -> Self {
        Self {
            local_root: local_root.into(),
            remote_root: remote_root.into(),
        }
    }
}

/// Translates local source paths to remote container/server paths and back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathMapper {
    mappings: Vec<PathMapping>,
}

impl PathMapper {
    /// Creates a mapper with the given entries (longest prefix matches first).
    pub fn new(mut mappings: Vec<PathMapping>) -> Self {
        mappings.sort_by(|a, b| {
            let a_len = a.local_root.to_string_lossy().len();
            let b_len = b.local_root.to_string_lossy().len();
            b_len.cmp(&a_len)
        });
        Self { mappings }
    }

    /// Adds a local <-> remote root mapping.
    pub fn add_mapping(&mut self, local_root: impl Into<PathBuf>, remote_root: impl Into<String>) {
        self.mappings
            .push(PathMapping::new(local_root, remote_root));
        self.mappings.sort_by(|a, b| {
            let a_len = a.local_root.to_string_lossy().len();
            let b_len = b.local_root.to_string_lossy().len();
            b_len.cmp(&a_len)
        });
    }

    /// Returns all configured path mappings.
    pub fn mappings(&self) -> &[PathMapping] {
        &self.mappings
    }

    /// Converts a local filesystem path to the corresponding remote/container POSIX path.
    ///
    /// If no prefix matches, returns the local path normalized with forward slashes.
    pub fn to_remote(&self, local_path: &Path) -> String {
        let local_norm = normalize_slashes(&local_path.to_string_lossy());
        for mapping in &self.mappings {
            let local_root_owned = normalize_slashes(&mapping.local_root.to_string_lossy());
            let local_root = trim_trailing_slash(&local_root_owned);
            let remote_root_owned = normalize_slashes(&mapping.remote_root);
            let remote_root = trim_trailing_slash(&remote_root_owned);

            if local_norm == local_root {
                return if remote_root.is_empty() {
                    "/".to_string()
                } else {
                    remote_root.to_string()
                };
            }
            if let Some(rest) = strip_path_prefix(&local_norm, local_root) {
                return join_posix(remote_root, rest);
            }
        }
        local_norm
    }

    /// Converts a remote/container path back to a local `PathBuf`.
    ///
    /// If no prefix matches, returns `PathBuf::from(remote_path)`.
    pub fn to_local(&self, remote_path: &str) -> PathBuf {
        let remote_norm = normalize_slashes(remote_path);

        // Sort candidate checks by longest remote_root so nested mounts win.
        let mut by_remote: Vec<&PathMapping> = self.mappings.iter().collect();
        by_remote.sort_by_key(|b| std::cmp::Reverse(b.remote_root.len()));

        for mapping in by_remote {
            let remote_root_owned = normalize_slashes(&mapping.remote_root);
            let remote_root = trim_trailing_slash(&remote_root_owned);
            if remote_norm == remote_root {
                return mapping.local_root.clone();
            }
            if let Some(rest) = strip_path_prefix(&remote_norm, remote_root) {
                let mut local = mapping.local_root.clone();
                for segment in rest.split('/').filter(|s| !s.is_empty()) {
                    local.push(segment);
                }
                return local;
            }
        }
        PathBuf::from(remote_path)
    }

    /// Renders `remote_root -> local_root` map in the format expected by Xdebug/DAP `pathMappings`.
    pub fn to_dap_map(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for m in &self.mappings {
            map.insert(
                m.remote_root.clone(),
                m.local_root.to_string_lossy().into_owned(),
            );
        }
        map
    }
}

fn normalize_slashes(raw: &str) -> String {
    raw.replace('\\', "/")
}

fn trim_trailing_slash(path: &str) -> &str {
    if path == "/" {
        "/"
    } else {
        path.trim_end_matches('/')
    }
}

fn strip_path_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix == "/" {
        return path.strip_prefix('/');
    }
    let rest = path.strip_prefix(prefix)?;
    rest.strip_prefix('/')
}

fn join_posix(root: &str, rel: &str) -> String {
    let rel = rel.trim_start_matches('/');
    if root == "/" || root.is_empty() {
        format!("/{rel}")
    } else if rel.is_empty() {
        root.to_string()
    } else {
        format!("{root}/{rel}")
    }
}

/// Xdebug 3 specific configuration (incoming listener, Docker path mapping, and A15 Swoole note).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XdebugConfig {
    pub listen_host: String,
    pub listen_port: u16,
    pub ide_key: Option<String>,
    pub path_mappings: Vec<PathMapping>,
    pub swoole_coroutines_disabled: bool,
    pub swoole_coroutine_note: String,
}

impl Default for XdebugConfig {
    fn default() -> Self {
        Self {
            listen_host: "0.0.0.0".to_string(),
            listen_port: 9003,
            ide_key: Some("GLCODE".to_string()),
            path_mappings: Vec::new(),
            swoole_coroutines_disabled: false,
            swoole_coroutine_note: SWOOLE_XDEBUG_NOTE.to_string(),
        }
    }
}

/// Complete launch/connection specification for a debug adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterConfig {
    pub kind: DebugAdapterKind,
    pub adapter_id: String,
    pub display_name: String,
    pub command: String,
    pub args: Vec<String>,
    pub fallback_commands: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub transport: TransportMode,
    pub path_mapper: PathMapper,
    pub xdebug: Option<XdebugConfig>,
    pub supports_memory_view: bool,
    pub supports_disassembly: bool,
    pub supports_goroutines: bool,
    pub notes: Vec<String>,
}

/// Registry of built-in and custom debug adapter configurations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdapterRegistry {
    adapters: BTreeMap<DebugAdapterKind, AdapterConfig>,
}

impl AdapterRegistry {
    /// Constructs the registry populated with all 6 built-in adapters.
    pub fn builtin() -> Self {
        let mut reg = Self::default();
        reg.register(Self::delve_default());
        reg.register(Self::codelldb_default());
        reg.register(Self::debugpy_default());
        reg.register(Self::js_debug_default());
        reg.register(Self::xdebug_default());
        reg.register(Self::java_debug_default());
        reg
    }

    pub fn delve_default() -> AdapterConfig {
        AdapterConfig {
            kind: DebugAdapterKind::Delve,
            adapter_id: "go".to_string(),
            display_name: "Delve (Go)".to_string(),
            command: "dlv".to_string(),
            args: vec!["dap".to_string()],
            fallback_commands: Vec::new(),
            env: BTreeMap::new(),
            transport: TransportMode::Stdio,
            path_mapper: PathMapper::default(),
            xdebug: None,
            supports_memory_view: true,
            supports_disassembly: true,
            supports_goroutines: true,
            notes: vec!["Supports Go goroutines inspection, memory read, and disassembly.".into()],
        }
    }

    pub fn codelldb_default() -> AdapterConfig {
        AdapterConfig {
            kind: DebugAdapterKind::CodeLldb,
            adapter_id: "lldb".to_string(),
            display_name: "CodeLLDB / lldb-dap (Rust/C/C++)".to_string(),
            command: "codelldb".to_string(),
            args: vec!["--port".to_string(), "0".to_string()],
            fallback_commands: vec!["lldb-dap".to_string()],
            env: BTreeMap::new(),
            transport: TransportMode::Stdio,
            path_mapper: PathMapper::default(),
            xdebug: None,
            supports_memory_view: true,
            supports_disassembly: true,
            supports_goroutines: false,
            notes: vec!["Falls back to lldb-dap when codelldb is not installed.".into()],
        }
    }

    pub fn debugpy_default() -> AdapterConfig {
        AdapterConfig {
            kind: DebugAdapterKind::DebugPy,
            adapter_id: "python".to_string(),
            display_name: "debugpy (Python)".to_string(),
            command: "python3".to_string(),
            args: vec!["-m".to_string(), "debugpy.adapter".to_string()],
            fallback_commands: vec!["python".to_string()],
            env: BTreeMap::new(),
            transport: TransportMode::Stdio,
            path_mapper: PathMapper::default(),
            xdebug: None,
            supports_memory_view: false,
            supports_disassembly: false,
            supports_goroutines: false,
            notes: vec!["Runs python3 -m debugpy.adapter over stdio.".into()],
        }
    }

    pub fn js_debug_default() -> AdapterConfig {
        AdapterConfig {
            kind: DebugAdapterKind::JsDebug,
            adapter_id: "pwa-node".to_string(),
            display_name: "js-debug (Node.js / Chrome)".to_string(),
            command: "node".to_string(),
            args: vec!["dapDebugServer.js".to_string()],
            fallback_commands: vec!["js-debug-adapter".to_string()],
            env: BTreeMap::new(),
            transport: TransportMode::TcpConnect {
                host: "127.0.0.1".to_string(),
                port: 8123,
            },
            path_mapper: PathMapper::default(),
            xdebug: None,
            supports_memory_view: false,
            supports_disassembly: false,
            supports_goroutines: false,
            notes: vec![
                "Supports both Node.js (pwa-node) and browser (pwa-chrome) debug targets.".into(),
            ],
        }
    }

    pub fn xdebug_default() -> AdapterConfig {
        let xdebug = XdebugConfig::default();
        AdapterConfig {
            kind: DebugAdapterKind::Xdebug,
            adapter_id: "php".to_string(),
            display_name: "Xdebug 3 (PHP)".to_string(),
            command: "node".to_string(),
            args: vec!["phpDebug.js".to_string()],
            fallback_commands: vec!["vscode-php-debug".to_string()],
            env: BTreeMap::new(),
            transport: TransportMode::TcpListen {
                host: xdebug.listen_host.clone(),
                port: xdebug.listen_port,
            },
            path_mapper: PathMapper::default(),
            xdebug: Some(xdebug),
            supports_memory_view: false,
            supports_disassembly: false,
            supports_goroutines: false,
            notes: vec![SWOOLE_XDEBUG_NOTE.to_string()],
        }
    }

    pub fn java_debug_default() -> AdapterConfig {
        AdapterConfig {
            kind: DebugAdapterKind::JavaDebug,
            adapter_id: "java".to_string(),
            display_name: "java-debug (JDWP)".to_string(),
            command: "java".to_string(),
            args: vec![
                "-agentlib:jdwp=transport=dt_socket,server=y,suspend=n,address=*:5005".to_string(),
            ],
            fallback_commands: Vec::new(),
            env: BTreeMap::new(),
            transport: TransportMode::TcpConnect {
                host: "127.0.0.1".to_string(),
                port: 5005,
            },
            path_mapper: PathMapper::default(),
            xdebug: None,
            supports_memory_view: false,
            supports_disassembly: false,
            supports_goroutines: false,
            notes: vec!["Connects via JDWP / java-debug-server.".into()],
        }
    }

    /// Builds an Xdebug 3 configuration pre-wired for Docker path mapping and incoming listener port.
    pub fn xdebug_docker(
        local_root: impl Into<PathBuf>,
        remote_root: impl Into<String>,
        listen_port: u16,
    ) -> AdapterConfig {
        let mapping = PathMapping::new(local_root, remote_root);
        let mut cfg = Self::xdebug_default();
        cfg.transport = TransportMode::TcpListen {
            host: "0.0.0.0".to_string(),
            port: listen_port,
        };
        cfg.path_mapper = PathMapper::new(vec![mapping.clone()]);
        if let Some(ref mut xd) = cfg.xdebug {
            xd.listen_port = listen_port;
            xd.path_mappings = vec![mapping];
        }
        cfg
    }

    pub fn register(&mut self, config: AdapterConfig) {
        self.adapters.insert(config.kind, config);
    }

    pub fn get(&self, kind: DebugAdapterKind) -> Option<&AdapterConfig> {
        self.adapters.get(&kind)
    }

    pub fn list(&self) -> Vec<&AdapterConfig> {
        self.adapters.values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_registry_contains_all_six_adapters() {
        let reg = AdapterRegistry::builtin();
        assert_eq!(reg.list().len(), 6);

        let dlv = reg.get(DebugAdapterKind::Delve).unwrap();
        assert_eq!(dlv.command, "dlv");
        assert_eq!(dlv.args, vec!["dap"]);
        assert!(dlv.supports_goroutines);
        assert!(dlv.supports_disassembly);

        let lldb = reg.get(DebugAdapterKind::CodeLldb).unwrap();
        assert!(lldb.fallback_commands.contains(&"lldb-dap".to_string()));
        assert!(lldb.supports_memory_view);

        let py = reg.get(DebugAdapterKind::DebugPy).unwrap();
        assert_eq!(py.command, "python3");
        assert_eq!(py.args, vec!["-m", "debugpy.adapter"]);

        let xdebug = reg.get(DebugAdapterKind::Xdebug).unwrap();
        assert_eq!(
            xdebug.transport,
            TransportMode::TcpListen {
                host: "0.0.0.0".to_string(),
                port: 9003
            }
        );
        let xd = xdebug.xdebug.as_ref().unwrap();
        assert!(xd.swoole_coroutine_note.contains("Swoole"));
        assert!(xd.swoole_coroutine_note.contains("coroutine"));

        let java = reg.get(DebugAdapterKind::JavaDebug).unwrap();
        assert_eq!(java.adapter_id, "java");
    }

    #[test]
    fn docker_path_mapping_roundtrip_and_longest_prefix() {
        let mapper = PathMapper::new(vec![
            PathMapping::new("/home/dev/project", "/var/www/html"),
            PathMapping::new("/home/dev/project/vendor/pkg", "/opt/shared/pkg"),
        ]);

        assert_eq!(
            mapper.to_remote(Path::new("/home/dev/project/app/Http/Kernel.php")),
            "/var/www/html/app/Http/Kernel.php"
        );
        assert_eq!(
            mapper.to_remote(Path::new("/home/dev/project/vendor/pkg/src/Lib.php")),
            "/opt/shared/pkg/src/Lib.php"
        );
        assert_eq!(
            mapper.to_local("/var/www/html/app/Http/Kernel.php"),
            PathBuf::from("/home/dev/project/app/Http/Kernel.php")
        );
        assert_eq!(
            mapper.to_local("/opt/shared/pkg/src/Lib.php"),
            PathBuf::from("/home/dev/project/vendor/pkg/src/Lib.php")
        );
        // Unmapped paths pass through untouched.
        assert_eq!(
            mapper.to_remote(Path::new("/tmp/other.php")),
            "/tmp/other.php"
        );
        assert_eq!(
            mapper.to_local("/usr/share/php/stub.php"),
            PathBuf::from("/usr/share/php/stub.php")
        );

        let xdebug_cfg = AdapterRegistry::xdebug_docker("/home/dev/project", "/var/www/html", 9004);
        assert_eq!(
            xdebug_cfg
                .path_mapper
                .to_remote(Path::new("/home/dev/project/index.php")),
            "/var/www/html/index.php"
        );
        assert_eq!(
            xdebug_cfg.path_mapper.to_dap_map().get("/var/www/html"),
            Some(&"/home/dev/project".to_string())
        );
    }
}
