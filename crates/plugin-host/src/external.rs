use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use glcode_plugin_api::{
    check_api_compatibility, current_api_version, ApiVersionError, PluginManifest, PluginTier,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Safety cap for a single JSON-RPC 2.0 stdio frame (16 MiB).
pub const MAX_JSONRPC_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Errors raised by Tier 3 external process plugins.
#[derive(Debug, Error)]
pub enum ExternalPluginError {
    #[error("plugin '{id}' has tier {tier:?}, expected ExternalProcess")]
    WrongTier { id: String, tier: PluginTier },
    #[error("API version mismatch for plugin '{id}': {source}")]
    IncompatibleApi {
        id: String,
        #[source]
        source: Box<ApiVersionError>,
    },
    #[error("external plugin '{id}' is missing executable entry")]
    MissingEntry { id: String },
    #[error("permission denied: plugin '{id}' does not declare Capability::Exec for '{program}'")]
    PermissionDenied { id: String, program: String },
    #[error("JSON-RPC frame exceeds maximum size ({actual} > {max} bytes)")]
    FrameTooLarge { actual: usize, max: usize },
    #[error("invalid JSON-RPC Content-Length header: {0}")]
    InvalidHeader(String),
    #[error("external plugin closed stdio stream unexpectedly")]
    StreamClosed,
    #[error("JSON-RPC error {code}: {message}")]
    RpcRemoteError { code: i64, message: String },
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// JSON-RPC 2.0 request payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 notification payload (no `id`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcErrorObject {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// JSON-RPC 2.0 response payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcErrorObject>,
}

/// Write a `Content-Length` framed JSON-RPC 2.0 message to `writer`.
pub fn write_jsonrpc_message<W: Write, T: Serialize>(
    writer: &mut W,
    message: &T,
) -> Result<(), ExternalPluginError> {
    let body = serde_json::to_vec(message)?;
    if body.len() > MAX_JSONRPC_FRAME_BYTES {
        return Err(ExternalPluginError::FrameTooLarge {
            actual: body.len(),
            max: MAX_JSONRPC_FRAME_BYTES,
        });
    }
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()?;
    Ok(())
}

/// Read a single `Content-Length` framed JSON-RPC 2.0 JSON value from `reader`.
pub fn read_jsonrpc_value<R: BufRead>(
    reader: &mut R,
) -> Result<serde_json::Value, ExternalPluginError> {
    let mut content_length: Option<usize> = None;
    let mut header_line = String::new();

    loop {
        header_line.clear();
        let bytes_read = reader.read_line(&mut header_line)?;
        if bytes_read == 0 {
            return Err(ExternalPluginError::StreamClosed);
        }
        let trimmed = header_line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':') {
            if name.eq_ignore_ascii_case("Content-Length") {
                let len = val
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| ExternalPluginError::InvalidHeader(trimmed.to_string()))?;
                if len > MAX_JSONRPC_FRAME_BYTES {
                    return Err(ExternalPluginError::FrameTooLarge {
                        actual: len,
                        max: MAX_JSONRPC_FRAME_BYTES,
                    });
                }
                content_length = Some(len);
            }
        }
    }

    let len = content_length.ok_or_else(|| {
        ExternalPluginError::InvalidHeader("missing Content-Length header".to_string())
    })?;

    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            ExternalPluginError::StreamClosed
        } else {
            ExternalPluginError::Io(e)
        }
    })?;

    Ok(serde_json::from_slice(&body)?)
}

/// Supervised Tier 3 external process plugin speaking JSON-RPC 2.0 over stdio.
pub struct ExternalPluginProcess {
    plugin_id: String,
    program: String,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
    notifications: Vec<JsonRpcNotification>,
    stderr_logs: Arc<Mutex<Vec<String>>>,
    stderr_thread: Option<JoinHandle<()>>,
}

impl ExternalPluginProcess {
    /// Validate manifest tier, API version, and `Capability::Exec` before spawning the external binary.
    /// Starts the plugin's entry program.
    ///
    /// `user_grants` are the capabilities the *user* approved for this plugin (e.g. in the
    /// install consent dialog). A manifest declaring `Exec` for its own entry proves nothing —
    /// any plugin can write that — so the program must be allowed both by the manifest and by
    /// the user's grants.
    pub fn spawn(
        manifest: &PluginManifest,
        user_grants: &glcode_plugin_api::PermissionSet,
        extra_args: &[String],
        cwd: &Path,
    ) -> Result<Self, ExternalPluginError> {
        if manifest.tier != PluginTier::ExternalProcess {
            return Err(ExternalPluginError::WrongTier {
                id: manifest.id.clone(),
                tier: manifest.tier,
            });
        }

        check_api_compatibility(&current_api_version(), &manifest.api_version).map_err(
            |source| ExternalPluginError::IncompatibleApi {
                id: manifest.id.clone(),
                source: Box::new(source),
            },
        )?;

        let program = manifest
            .entry
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ExternalPluginError::MissingEntry {
                id: manifest.id.clone(),
            })?;

        // External process plugins strictly require Capability::Exec, declared
        // by the manifest *and* granted by the user.
        if !manifest.permission_set().allows_exec(program) || !user_grants.allows_exec(program) {
            return Err(ExternalPluginError::PermissionDenied {
                id: manifest.id.clone(),
                program: program.to_string(),
            });
        }

        // Own process group: a plugin's child processes inherit its stderr pipe, so stopping
        // only the plugin left them holding the pipe open and `shutdown` waited forever.
        let mut cmd = Command::new(program);
        cmd.args(extra_args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = glcode_common::process::spawn_in_new_group(&mut cmd).spawn()?;

        let stdin = child.stdin.take().ok_or_else(|| {
            ExternalPluginError::Io(std::io::Error::other("failed to capture child stdin"))
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            ExternalPluginError::Io(std::io::Error::other("failed to capture child stdout"))
        })?;
        let stderr = child.stderr.take();

        let stderr_logs = Arc::new(Mutex::new(Vec::new()));
        let stderr_thread = stderr.map(|pipe| {
            let logs_ref = Arc::clone(&stderr_logs);
            thread::spawn(move || {
                let reader = BufReader::new(pipe);
                for line in reader.lines().map_while(Result::ok) {
                    if let Ok(mut guard) = logs_ref.lock() {
                        guard.push(line);
                    }
                }
            })
        });

        Ok(Self {
            plugin_id: manifest.id.clone(),
            program: program.to_string(),
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
            notifications: Vec::new(),
            stderr_logs,
            stderr_thread,
        })
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn program(&self) -> &str {
        &self.program
    }

    /// Send a JSON-RPC 2.0 request and wait for the matching response, buffering interleaved notifications.
    pub fn call(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, ExternalPluginError> {
        let id = self.next_id;
        self.next_id += 1;

        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id,
            method: method.to_string(),
            params,
        };
        write_jsonrpc_message(&mut self.stdin, &req)?;

        loop {
            let raw = read_jsonrpc_value(&mut self.stdout)?;
            if raw.get("id").is_none() {
                if let Ok(notif) = serde_json::from_value::<JsonRpcNotification>(raw) {
                    self.notifications.push(notif);
                }
                continue;
            }

            let resp: JsonRpcResponse = serde_json::from_value(raw)?;
            if resp.id != id {
                continue;
            }
            if let Some(err) = resp.error {
                return Err(ExternalPluginError::RpcRemoteError {
                    code: err.code,
                    message: err.message,
                });
            }
            return Ok(resp.result.unwrap_or(serde_json::Value::Null));
        }
    }

    /// Send a JSON-RPC 2.0 notification (no response expected).
    pub fn notify(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<(), ExternalPluginError> {
        let notif = JsonRpcNotification {
            jsonrpc: "2.0".to_string(),
            method: method.to_string(),
            params,
        };
        write_jsonrpc_message(&mut self.stdin, &notif)
    }

    /// Drain notifications received while awaiting RPC responses.
    pub fn drain_notifications(&mut self) -> Vec<JsonRpcNotification> {
        std::mem::take(&mut self.notifications)
    }

    /// Snapshot captured stderr log lines emitted by the external process.
    pub fn captured_logs(&self) -> Vec<String> {
        self.stderr_logs
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Gracefully terminate the child process and join the stderr log collector.
    pub fn shutdown(&mut self) -> Result<(), ExternalPluginError> {
        // Stops the plugin and everything it started, then collects the rest of its stderr.
        glcode_common::process::terminate_tree(&mut self.child, PLUGIN_STOP_GRACE);
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
        Ok(())
    }
}

/// How long a plugin gets to exit after `SIGTERM` before its process group is killed.
const PLUGIN_STOP_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

impl Drop for ExternalPluginProcess {
    fn drop(&mut self) {
        glcode_common::process::terminate_tree(&mut self.child, PLUGIN_STOP_GRACE);
        // Not joined: a process that left the group (`setsid`) could keep the pipe open, and
        // dropping must never block. The reader thread ends when the pipe closes.
        self.stderr_thread.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glcode_plugin_api::{Capability, DeclarativeContributions};
    use semver::Version;
    use std::io::Cursor;

    #[test]
    fn jsonrpc_content_length_framing_roundtrip() {
        let req = JsonRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: 7,
            method: "plugin/analyze".to_string(),
            params: Some(serde_json::json!({ "path": "main.go" })),
        };

        let mut wire = Vec::new();
        write_jsonrpc_message(&mut wire, &req).expect("write frame");

        let header_preview = String::from_utf8_lossy(&wire);
        assert!(header_preview.starts_with("Content-Length: "));

        let mut reader = Cursor::new(wire);
        let decoded = read_jsonrpc_value(&mut reader).expect("read frame");
        let parsed: JsonRpcRequest = serde_json::from_value(decoded).unwrap();
        assert_eq!(parsed, req);
    }

    #[test]
    fn external_process_denied_without_exec_capability() {
        let manifest = PluginManifest {
            id: "community.external.analyzer".to_string(),
            name: "External Analyzer".to_string(),
            version: Version::new(0, 1, 0),
            api_version: Version::new(0, 1, 0),
            tier: PluginTier::ExternalProcess,
            description: String::new(),
            author: String::new(),
            license: "MIT".to_string(),
            entry: Some("/bin/sh".to_string()),
            capabilities: vec![Capability::FsRead], // Missing Exec!
            contributions: DeclarativeContributions::default(),
        };

        let err = ExternalPluginProcess::spawn(
            &manifest,
            &manifest.permission_set(),
            &[],
            &std::env::temp_dir(),
        )
        .err()
        .expect("must reject missing Exec capability");
        assert!(matches!(err, ExternalPluginError::PermissionDenied { .. }));

        // A manifest that grants itself Exec is still refused without the user's grant.
        let mut self_granting = manifest.clone();
        self_granting.capabilities = vec![Capability::Exec {
            allowed_programs: vec!["/bin/sh".to_string()],
        }];
        let err = ExternalPluginProcess::spawn(
            &self_granting,
            &glcode_plugin_api::PermissionSet::new(Vec::new()),
            &[],
            &std::env::temp_dir(),
        )
        .err()
        .expect("must reject without user grant");
        assert!(matches!(err, ExternalPluginError::PermissionDenied { .. }));
    }

    #[cfg(unix)] // The responder is a POSIX `sh` script.
    #[test]
    fn external_process_roundtrip_and_stderr_capture() {
        let manifest = PluginManifest {
            id: "community.external.echo".to_string(),
            name: "External Echo".to_string(),
            version: Version::new(0, 1, 0),
            api_version: Version::new(0, 1, 0),
            tier: PluginTier::ExternalProcess,
            description: String::new(),
            author: String::new(),
            license: "MIT".to_string(),
            entry: Some("/bin/sh".to_string()),
            capabilities: vec![Capability::Exec {
                allowed_programs: vec!["/bin/sh".to_string()],
            }],
            contributions: DeclarativeContributions::default(),
        };

        // Tiny POSIX sh responder that logs to stderr and answers one Content-Length JSON-RPC
        // message. It keeps reading stdin afterwards (until `shutdown` stops it): exiting right
        // away raced with the host writing the request and failed with EPIPE on fast machines.
        // `cat` runs as a child of `sh` holding the stderr pipe, so this also checks that
        // `shutdown` stops the plugin's whole process tree instead of hanging.
        let script = r#"
printf 'external-plugin-ready\n' >&2
body='{"jsonrpc":"2.0","id":1,"result":{"status":"pong"}}'
printf 'Content-Length: %d\r\n\r\n%s' "${#body}" "$body"
cat >/dev/null
"#;

        // The user approved exactly what the manifest requests.
        let mut proc = ExternalPluginProcess::spawn(
            &manifest,
            &manifest.permission_set(),
            &["-c".to_string(), script.to_string()],
            &std::env::temp_dir(),
        )
        .expect("spawn external process");

        let res = proc
            .call("ping", Some(serde_json::json!({})))
            .expect("rpc response");
        assert_eq!(res["status"], "pong");

        proc.shutdown().expect("shutdown");
        let logs = proc.captured_logs();
        assert!(logs
            .iter()
            .any(|line| line.contains("external-plugin-ready")));
    }
}
