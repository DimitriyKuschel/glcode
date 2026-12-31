//! Container runtime detection, native Unix domain socket HTTP/1.1 Docker
//! Engine API client (zero external HTTP crate dependencies), and safe CLI
//! command builders/executors for Docker Desktop, Docker Engine, Podman,
//! Colima, OrbStack, and remote SSH/TCP daemons.

use crate::error::{DockerError, DockerResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;

/// Supported local and remote container runtimes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerRuntime {
    DockerDesktop,
    DockerEngine,
    Podman,
    Colima,
    OrbStack,
    RemoteSsh(String),
    RemoteTcp(String),
}

impl ContainerRuntime {
    pub fn display_name(&self) -> String {
        match self {
            Self::DockerDesktop => "Docker Desktop".to_string(),
            Self::DockerEngine => "Docker Engine".to_string(),
            Self::Podman => "Podman".to_string(),
            Self::Colima => "Colima".to_string(),
            Self::OrbStack => "OrbStack".to_string(),
            Self::RemoteSsh(host) => format!("Remote SSH ({host})"),
            Self::RemoteTcp(addr) => format!("Remote TCP ({addr})"),
        }
    }

    pub fn cli_binary(&self) -> &'static str {
        match self {
            Self::Podman => "podman",
            _ => "docker",
        }
    }

    /// Returns the conventional Unix domain socket path for local runtimes.
    pub fn default_socket_path(&self) -> Option<PathBuf> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        match self {
            Self::DockerEngine => Some(PathBuf::from("/var/run/docker.sock")),
            Self::DockerDesktop => home
                .map(|h| h.join(".docker/run/docker.sock"))
                .filter(|p| p.exists())
                .or_else(|| Some(PathBuf::from("/var/run/docker.sock"))),
            Self::Colima => home.map(|h| h.join(".colima/default/docker.sock")),
            Self::OrbStack => home.map(|h| h.join(".orbstack/run/docker.sock")),
            Self::Podman => {
                if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
                    Some(PathBuf::from(xdg).join("podman/podman.sock"))
                } else {
                    Some(PathBuf::from("/run/podman/podman.sock"))
                }
            }
            Self::RemoteSsh(_) | Self::RemoteTcp(_) => None,
        }
    }

    /// Returns the `DOCKER_HOST` endpoint URI for this runtime if applicable.
    pub fn docker_host_uri(&self) -> Option<String> {
        match self {
            Self::RemoteSsh(target) => {
                if target.starts_with("ssh://") {
                    Some(target.clone())
                } else {
                    Some(format!("ssh://{target}"))
                }
            }
            Self::RemoteTcp(target) => {
                if target.starts_with("tcp://") {
                    Some(target.clone())
                } else {
                    Some(format!("tcp://{target}"))
                }
            }
            Self::Colima | Self::OrbStack | Self::DockerDesktop => self
                .default_socket_path()
                .map(|p| format!("unix://{}", p.display())),
            Self::DockerEngine | Self::Podman => None,
        }
    }

    /// Probes standard socket paths and `DOCKER_HOST` to list available runtimes.
    pub fn detect_available() -> Vec<Self> {
        let mut found = Vec::new();
        if let Ok(host) = std::env::var("DOCKER_HOST") {
            if host.starts_with("ssh://") {
                found.push(Self::RemoteSsh(host));
            } else if host.starts_with("tcp://") {
                found.push(Self::RemoteTcp(host));
            }
        }
        for candidate in [
            Self::OrbStack,
            Self::Colima,
            Self::DockerDesktop,
            Self::DockerEngine,
            Self::Podman,
        ] {
            if let Some(path) = candidate.default_socket_path() {
                if path.exists() && !found.contains(&candidate) {
                    found.push(candidate);
                }
            }
        }
        found
    }
}

/// Published/exposed port entry on a container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerPort {
    pub ip: Option<String>,
    pub private_port: u16,
    pub public_port: Option<u16>,
    pub protocol: String,
}

/// Container metadata returned by Docker Engine API (`/containers/json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerInfo {
    pub id: String,
    pub short_id: String,
    pub names: Vec<String>,
    pub image: String,
    pub state: String,
    pub status: String,
    pub created: i64,
    pub ports: Vec<ContainerPort>,
    pub labels: BTreeMap<String, String>,
}

/// Image metadata returned by Docker Engine API (`/images/json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInfo {
    pub id: String,
    pub repo_tags: Vec<String>,
    pub size_bytes: i64,
    pub created: i64,
}

/// Volume metadata returned by Docker Engine API (`/volumes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    pub labels: BTreeMap<String, String>,
}

/// Network metadata returned by Docker Engine API (`/networks`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkInfo {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: String,
}

/// Docker Engine version summary (`/version`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineVersionInfo {
    pub version: String,
    pub api_version: String,
    pub os: String,
    pub arch: String,
}

/// Live resource usage snapshot from `docker stats --no-stream --format '{{json .}}'`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerStats {
    pub id: String,
    pub name: String,
    pub cpu_perc: String,
    pub mem_usage: String,
    pub mem_perc: String,
    pub net_io: String,
    pub block_io: String,
    pub pids: String,
}

/// Entry returned by container filesystem browsing (`list_files_in_container`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerFileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub permissions: String,
}

/// Serializable CLI command invocation for Docker / Podman / Compose operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockerCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl DockerCommandSpec {
    pub fn execute(&self) -> DockerResult<String> {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        let output = cmd.output()?;
        if !output.status.success() {
            return Err(DockerError::CommandFailed {
                program: self.program.clone(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Executes the command and combines both stdout and stderr (essential for
    /// `docker logs` and `docker exec`, where apps often log to stderr).
    pub fn execute_combined(&self) -> DockerResult<String> {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        let output = cmd.output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            let msg = if stderr.trim().is_empty() {
                stdout.trim().to_string()
            } else {
                stderr.trim().to_string()
            };
            return Err(DockerError::CommandFailed {
                program: self.program.clone(),
                stderr: msg,
            });
        }
        let mut combined = String::with_capacity(stdout.len() + stderr.len() + 1);
        combined.push_str(&stdout);
        if !stderr.is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&stderr);
        }
        Ok(combined)
    }

    /// Executes a command and returns `(exit_code, combined_output)` without failing on non-zero exit.
    pub fn execute_capture(&self) -> DockerResult<(i32, String)> {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        let output = cmd.output()?;
        let code = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let mut combined = String::with_capacity(stdout.len() + stderr.len() + 1);
        combined.push_str(&stdout);
        if !stderr.is_empty() {
            if !combined.is_empty() && !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push_str(&stderr);
        }
        Ok((code, combined))
    }
}

/// Container and Docker Compose manager supporting both native Unix socket
/// HTTP/1.1 queries and runtime-aware CLI execution.
#[derive(Debug, Clone)]
pub struct DockerClient {
    runtime: ContainerRuntime,
    socket_path: Option<PathBuf>,
    timeout: Duration,
}

impl Default for DockerClient {
    fn default() -> Self {
        Self::new(ContainerRuntime::DockerEngine)
    }
}

impl DockerClient {
    pub fn new(runtime: ContainerRuntime) -> Self {
        let socket_path = runtime.default_socket_path();
        Self {
            runtime,
            socket_path,
            timeout: Duration::from_secs(10),
        }
    }

    pub fn with_socket(runtime: ContainerRuntime, socket_path: impl Into<PathBuf>) -> Self {
        Self {
            runtime,
            socket_path: Some(socket_path.into()),
            timeout: Duration::from_secs(10),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn runtime(&self) -> &ContainerRuntime {
        &self.runtime
    }

    pub fn socket_path(&self) -> Option<&Path> {
        self.socket_path.as_deref()
    }

    /// Performs a raw HTTP/1.1 `GET` request directly over the configured Unix
    /// domain socket (default `/var/run/docker.sock`) without external HTTP crates.
    pub fn unix_socket_get(&self, path: &str) -> DockerResult<String> {
        let sock = self
            .socket_path
            .as_deref()
            .ok_or_else(|| DockerError::NoSocketPath(self.runtime.display_name()))?;
        unix_socket_http_get(sock, path, self.timeout)
    }

    /// `GET /containers/json?all=...` over Unix socket with automatic CLI fallback
    /// (for rootless Docker, Docker Desktop contexts, Podman, or remote SSH/TCP).
    pub fn list_containers(&self, all: bool) -> DockerResult<Vec<ContainerInfo>> {
        let endpoint = if all {
            "/containers/json?all=true"
        } else {
            "/containers/json"
        };
        match self.unix_socket_get(endpoint) {
            Ok(body) => parse_containers_json(&body),
            Err(sock_err) => {
                let mut args = vec!["ps".to_string()];
                if all {
                    args.push("-a".to_string());
                }
                args.push("--no-trunc".to_string());
                args.push("--format".to_string());
                args.push("{{json .}}".to_string());
                self.build_cli(args)
                    .execute()
                    .and_then(|out| parse_cli_ps_json(&out))
                    .map_err(|_| sock_err)
            }
        }
    }

    /// `GET /images/json` over Unix socket with CLI fallback.
    pub fn list_images(&self) -> DockerResult<Vec<ImageInfo>> {
        match self.unix_socket_get("/images/json") {
            Ok(body) => parse_images_json(&body),
            Err(sock_err) => self
                .build_cli(vec![
                    "images".to_string(),
                    "--no-trunc".to_string(),
                    "--format".to_string(),
                    "{{json .}}".to_string(),
                ])
                .execute()
                .and_then(|out| parse_cli_images_json(&out))
                .map_err(|_| sock_err),
        }
    }

    /// `GET /volumes` over Unix socket with CLI fallback.
    pub fn list_volumes(&self) -> DockerResult<Vec<VolumeInfo>> {
        match self.unix_socket_get("/volumes") {
            Ok(body) => parse_volumes_json(&body),
            Err(sock_err) => self
                .build_cli(vec![
                    "volume".to_string(),
                    "ls".to_string(),
                    "--format".to_string(),
                    "{{json .}}".to_string(),
                ])
                .execute()
                .and_then(|out| parse_cli_volumes_json(&out))
                .map_err(|_| sock_err),
        }
    }

    /// `GET /networks` over Unix socket with CLI fallback.
    pub fn list_networks(&self) -> DockerResult<Vec<NetworkInfo>> {
        match self.unix_socket_get("/networks") {
            Ok(body) => parse_networks_json(&body),
            Err(sock_err) => self
                .build_cli(vec![
                    "network".to_string(),
                    "ls".to_string(),
                    "--no-trunc".to_string(),
                    "--format".to_string(),
                    "{{json .}}".to_string(),
                ])
                .execute()
                .and_then(|out| parse_cli_networks_json(&out))
                .map_err(|_| sock_err),
        }
    }

    /// `GET /version` over Unix socket with CLI fallback.
    pub fn engine_version(&self) -> DockerResult<EngineVersionInfo> {
        match self.unix_socket_get("/version") {
            Ok(body) => parse_version_json(&body),
            Err(sock_err) => self
                .build_cli(vec![
                    "version".to_string(),
                    "--format".to_string(),
                    "{{json .}}".to_string(),
                ])
                .execute()
                .and_then(|out| parse_cli_version_json(&out))
                .map_err(|_| sock_err),
        }
    }

    fn build_cli(&self, args: Vec<String>) -> DockerCommandSpec {
        let mut env = BTreeMap::new();
        if let Some(host_uri) = self.runtime.docker_host_uri() {
            env.insert("DOCKER_HOST".to_string(), host_uri);
        }
        DockerCommandSpec {
            program: self.runtime.cli_binary().to_string(),
            args,
            env,
        }
    }

    pub fn start_command(&self, container: &str) -> DockerCommandSpec {
        self.build_cli(vec!["start".to_string(), container.to_string()])
    }

    pub fn stop_command(&self, container: &str) -> DockerCommandSpec {
        self.build_cli(vec!["stop".to_string(), container.to_string()])
    }

    pub fn restart_command(&self, container: &str) -> DockerCommandSpec {
        self.build_cli(vec!["restart".to_string(), container.to_string()])
    }

    pub fn remove_command(&self, container: &str, force: bool) -> DockerCommandSpec {
        let mut args = vec!["rm".to_string()];
        if force {
            args.push("-f".to_string());
        }
        args.push(container.to_string());
        self.build_cli(args)
    }

    pub fn logs_command(
        &self,
        container: &str,
        follow: bool,
        tail: Option<usize>,
    ) -> DockerCommandSpec {
        self.logs_command_with_options(container, follow, false, tail)
    }

    pub fn logs_command_with_options(
        &self,
        container: &str,
        follow: bool,
        timestamps: bool,
        tail: Option<usize>,
    ) -> DockerCommandSpec {
        let mut args = vec!["logs".to_string()];
        if follow {
            args.push("-f".to_string());
        }
        if timestamps {
            args.push("--timestamps".to_string());
        }
        if let Some(n) = tail {
            args.push("--tail".to_string());
            args.push(n.to_string());
        }
        args.push(container.to_string());
        self.build_cli(args)
    }

    pub fn inspect_command(&self, target: &str) -> DockerCommandSpec {
        self.build_cli(vec!["inspect".to_string(), target.to_string()])
    }

    pub fn stats_command(&self, target: Option<&str>) -> DockerCommandSpec {
        let mut args = vec![
            "stats".to_string(),
            "--no-stream".to_string(),
            "--format".to_string(),
            "{{json .}}".to_string(),
        ];
        if let Some(c) = target {
            if !c.trim().is_empty() {
                args.push(c.to_string());
            }
        }
        self.build_cli(args)
    }

    pub fn exec_command(
        &self,
        container: &str,
        cmd: &[&str],
        interactive_tty: bool,
    ) -> DockerCommandSpec {
        let mut args = vec!["exec".to_string()];
        if interactive_tty {
            args.push("-it".to_string());
        }
        args.push(container.to_string());
        if cmd.is_empty() {
            args.push("/bin/sh".to_string());
        } else {
            args.extend(cmd.iter().map(|s| (*s).to_string()));
        }
        self.build_cli(args)
    }

    pub fn exec_shell_command(
        &self,
        container: &str,
        shell: &str,
        user: Option<&str>,
    ) -> DockerCommandSpec {
        let mut args = vec!["exec".to_string(), "-it".to_string()];
        if let Some(u) = user.filter(|u| !u.trim().is_empty()) {
            args.push("-u".to_string());
            args.push(u.trim().to_string());
        }
        args.push(container.to_string());
        if shell == "auto" || shell.trim().is_empty() {
            args.push("/bin/sh".to_string());
            args.push("-c".to_string());
            args.push(
                "if command -v bash >/dev/null 2>&1; then exec bash; else exec /bin/sh; fi"
                    .to_string(),
            );
        } else {
            args.push(shell.to_string());
        }
        self.build_cli(args)
    }

    pub fn exec_one_shot_command(
        &self,
        container: &str,
        shell_cmd: &str,
        user: Option<&str>,
    ) -> DockerCommandSpec {
        let mut args = vec!["exec".to_string()];
        if let Some(u) = user.filter(|u| !u.trim().is_empty()) {
            args.push("-u".to_string());
            args.push(u.trim().to_string());
        }
        args.push(container.to_string());
        args.push("/bin/sh".to_string());
        args.push("-c".to_string());
        args.push(shell_cmd.to_string());
        self.build_cli(args)
    }

    pub fn pull_image_command(&self, image: &str) -> DockerCommandSpec {
        self.build_cli(vec!["pull".to_string(), image.to_string()])
    }

    pub fn remove_image_command(&self, image: &str, force: bool) -> DockerCommandSpec {
        let mut args = vec!["rmi".to_string()];
        if force {
            args.push("-f".to_string());
        }
        args.push(image.to_string());
        self.build_cli(args)
    }

    pub fn remove_volume_command(&self, name: &str, force: bool) -> DockerCommandSpec {
        let mut args = vec!["volume".to_string(), "rm".to_string()];
        if force {
            args.push("-f".to_string());
        }
        args.push(name.to_string());
        self.build_cli(args)
    }

    pub fn remove_network_command(&self, id: &str) -> DockerCommandSpec {
        self.build_cli(vec![
            "network".to_string(),
            "rm".to_string(),
            id.to_string(),
        ])
    }

    pub fn run_container_command(
        &self,
        image: &str,
        name: Option<&str>,
        ports: &[String],
        envs: &[String],
        cmd: &[String],
        detach: bool,
    ) -> DockerCommandSpec {
        let mut args = vec!["run".to_string()];
        if detach {
            args.push("-d".to_string());
        }
        if let Some(n) = name.filter(|s| !s.trim().is_empty()) {
            args.push("--name".to_string());
            args.push(n.trim().to_string());
        }
        for p in ports {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                args.push("-p".to_string());
                args.push(trimmed.to_string());
            }
        }
        for e in envs {
            let trimmed = e.trim();
            if !trimmed.is_empty() {
                args.push("-e".to_string());
                args.push(trimmed.to_string());
            }
        }
        args.push(image.to_string());
        args.extend(cmd.iter().cloned());
        self.build_cli(args)
    }

    pub fn compose_up_build_command(
        &self,
        compose_file: Option<&str>,
        services: &[&str],
    ) -> DockerCommandSpec {
        let mut args = vec!["compose".to_string()];
        if let Some(file) = compose_file {
            args.push("-f".to_string());
            args.push(file.to_string());
        }
        args.push("up".to_string());
        args.push("-d".to_string());
        args.push("--build".to_string());
        args.extend(services.iter().map(|s| (*s).to_string()));
        self.build_cli(args)
    }

    pub fn compose_restart_command(
        &self,
        compose_file: Option<&str>,
        services: &[&str],
    ) -> DockerCommandSpec {
        let mut args = vec!["compose".to_string()];
        if let Some(file) = compose_file {
            args.push("-f".to_string());
            args.push(file.to_string());
        }
        args.push("restart".to_string());
        args.extend(services.iter().map(|s| (*s).to_string()));
        self.build_cli(args)
    }

    pub fn compose_logs_command(
        &self,
        compose_file: Option<&str>,
        service: Option<&str>,
        follow: bool,
        tail: Option<usize>,
    ) -> DockerCommandSpec {
        let mut args = vec!["compose".to_string()];
        if let Some(file) = compose_file {
            args.push("-f".to_string());
            args.push(file.to_string());
        }
        args.push("logs".to_string());
        if follow {
            args.push("-f".to_string());
        }
        if let Some(n) = tail {
            args.push("--tail".to_string());
            args.push(n.to_string());
        }
        if let Some(svc) = service {
            args.push(svc.to_string());
        }
        self.build_cli(args)
    }

    pub fn list_files_in_container_command(
        &self,
        container: &str,
        path: &str,
    ) -> DockerCommandSpec {
        let dir = if path.is_empty() { "/" } else { path };
        self.exec_command(container, &["ls", "-la", dir], false)
    }

    pub fn compose_up_command(
        &self,
        compose_file: Option<&str>,
        services: &[&str],
        detach: bool,
    ) -> DockerCommandSpec {
        let mut args = vec!["compose".to_string()];
        if let Some(file) = compose_file {
            args.push("-f".to_string());
            args.push(file.to_string());
        }
        args.push("up".to_string());
        if detach {
            args.push("-d".to_string());
        }
        args.extend(services.iter().map(|s| (*s).to_string()));
        self.build_cli(args)
    }

    pub fn compose_down_command(
        &self,
        compose_file: Option<&str>,
        remove_volumes: bool,
    ) -> DockerCommandSpec {
        let mut args = vec!["compose".to_string()];
        if let Some(file) = compose_file {
            args.push("-f".to_string());
            args.push(file.to_string());
        }
        args.push("down".to_string());
        if remove_volumes {
            args.push("-v".to_string());
        }
        self.build_cli(args)
    }

    pub fn compose_ps_command(&self, compose_file: Option<&str>) -> DockerCommandSpec {
        let mut args = vec!["compose".to_string()];
        if let Some(file) = compose_file {
            args.push("-f".to_string());
            args.push(file.to_string());
        }
        args.push("ps".to_string());
        args.push("--format".to_string());
        args.push("json".to_string());
        self.build_cli(args)
    }

    // CLI executors delegating to the command builders.
    pub fn start(&self, container: &str) -> DockerResult<String> {
        self.start_command(container).execute()
    }

    pub fn stop(&self, container: &str) -> DockerResult<String> {
        self.stop_command(container).execute()
    }

    pub fn restart(&self, container: &str) -> DockerResult<String> {
        self.restart_command(container).execute()
    }

    pub fn remove(&self, container: &str, force: bool) -> DockerResult<String> {
        self.remove_command(container, force).execute()
    }

    pub fn logs(&self, container: &str, tail: Option<usize>) -> DockerResult<String> {
        self.logs_command(container, false, tail).execute_combined()
    }

    pub fn logs_with_timestamps(
        &self,
        container: &str,
        timestamps: bool,
        tail: Option<usize>,
    ) -> DockerResult<String> {
        self.logs_command_with_options(container, false, timestamps, tail)
            .execute_combined()
    }

    pub fn inspect(&self, target: &str) -> DockerResult<Value> {
        let stdout = self.inspect_command(target).execute()?;
        Ok(serde_json::from_str(&stdout)?)
    }

    pub fn container_stats(&self, target: Option<&str>) -> DockerResult<Vec<ContainerStats>> {
        let stdout = self.stats_command(target).execute()?;
        parse_stats_json(&stdout)
    }

    pub fn exec_capture(
        &self,
        container: &str,
        shell_cmd: &str,
        user: Option<&str>,
    ) -> DockerResult<(i32, String)> {
        self.exec_one_shot_command(container, shell_cmd, user)
            .execute_capture()
    }

    pub fn read_file_in_container(
        &self,
        container: &str,
        path: &str,
        max_bytes: usize,
    ) -> DockerResult<String> {
        let limit = max_bytes.max(1024);
        let cmd = self.build_cli(vec![
            "exec".to_string(),
            container.to_string(),
            "/bin/sh".to_string(),
            "-c".to_string(),
            "head -c \"$1\" -- \"$2\" 2>/dev/null || cat -- \"$2\"".to_string(),
            "--".to_string(),
            limit.to_string(),
            path.to_string(),
        ]);
        let mut out = cmd.execute()?;
        if out.len() > limit {
            let mut cut = limit;
            while !out.is_char_boundary(cut) && cut > 0 {
                cut -= 1;
            }
            out.truncate(cut);
            out.push_str("\n… [truncated]");
        }
        Ok(out)
    }

    pub fn pull_image(&self, image: &str) -> DockerResult<String> {
        self.pull_image_command(image).execute_combined()
    }

    pub fn remove_image(&self, image: &str, force: bool) -> DockerResult<String> {
        self.remove_image_command(image, force).execute_combined()
    }

    pub fn remove_volume(&self, name: &str, force: bool) -> DockerResult<String> {
        self.remove_volume_command(name, force).execute_combined()
    }

    pub fn remove_network(&self, id: &str) -> DockerResult<String> {
        self.remove_network_command(id).execute_combined()
    }

    pub fn run_container(
        &self,
        image: &str,
        name: Option<&str>,
        ports: &[String],
        envs: &[String],
        cmd: &[String],
        detach: bool,
    ) -> DockerResult<String> {
        self.run_container_command(image, name, ports, envs, cmd, detach)
            .execute_combined()
    }

    pub fn compose_up_build(
        &self,
        compose_file: Option<&str>,
        services: &[&str],
    ) -> DockerResult<String> {
        self.compose_up_build_command(compose_file, services)
            .execute_combined()
    }

    pub fn compose_restart(
        &self,
        compose_file: Option<&str>,
        services: &[&str],
    ) -> DockerResult<String> {
        self.compose_restart_command(compose_file, services)
            .execute_combined()
    }

    pub fn list_files_in_container(
        &self,
        container: &str,
        path: &str,
    ) -> DockerResult<Vec<ContainerFileEntry>> {
        let stdout = self
            .list_files_in_container_command(container, path)
            .execute()?;
        Ok(parse_ls_la_output(path, &stdout))
    }

    pub fn compose_up(
        &self,
        compose_file: Option<&str>,
        services: &[&str],
        detach: bool,
    ) -> DockerResult<String> {
        self.compose_up_command(compose_file, services, detach)
            .execute()
    }

    pub fn compose_down(
        &self,
        compose_file: Option<&str>,
        remove_volumes: bool,
    ) -> DockerResult<String> {
        self.compose_down_command(compose_file, remove_volumes)
            .execute()
    }

    pub fn compose_ps(&self, compose_file: Option<&str>) -> DockerResult<Vec<ContainerInfo>> {
        let stdout = self.compose_ps_command(compose_file).execute()?;
        parse_compose_ps_json(&stdout)
    }
}

#[cfg(unix)]
fn unix_socket_http_get(socket_path: &Path, path: &str, timeout: Duration) -> DockerResult<String> {
    let mut stream = UnixStream::connect(socket_path)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let req_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let request = format!(
        "GET {req_path} HTTP/1.1\r\nHost: localhost\r\nUser-Agent: glcode-docker/{}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
        env!("CARGO_PKG_VERSION")
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;

    let (status, body) = parse_http_response(&raw)?;
    if !(200..300).contains(&status) {
        return Err(DockerError::HttpStatus { status, body });
    }
    Ok(body)
}

#[cfg(not(unix))]
fn unix_socket_http_get(
    _socket_path: &Path,
    _path: &str,
    _timeout: Duration,
) -> DockerResult<String> {
    Err(DockerError::UnsupportedPlatform)
}

/// Parses an HTTP/1.1 response (supporting both `Content-Length` and
/// `Transfer-Encoding: chunked`) into `(status_code, body_utf8)`.
pub fn parse_http_response(raw: &[u8]) -> DockerResult<(u16, String)> {
    let header_end = find_subsequence(raw, b"\r\n\r\n")
        .ok_or_else(|| DockerError::HttpProtocol("missing HTTP header terminator".to_string()))?;

    let header_str = std::str::from_utf8(&raw[..header_end])
        .map_err(|e| DockerError::HttpProtocol(format!("invalid UTF-8 in HTTP headers: {e}")))?;
    let mut header_lines = header_str.split("\r\n");
    let status_line = header_lines
        .next()
        .ok_or_else(|| DockerError::HttpProtocol("empty HTTP response".to_string()))?;

    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            DockerError::HttpProtocol(format!("malformed HTTP status line: {status_line}"))
        })?;

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;

    for line in header_lines {
        if let Some((name, val)) = line.split_once(':') {
            let name_lower = name.trim().to_ascii_lowercase();
            let val_lower = val.trim().to_ascii_lowercase();
            if name_lower == "transfer-encoding" && val_lower.contains("chunked") {
                is_chunked = true;
            } else if name_lower == "content-length" {
                content_length = val.trim().parse::<usize>().ok();
            }
        }
    }

    let body_slice = &raw[header_end + 4..];
    let decoded = if is_chunked {
        decode_chunked_body(body_slice)?
    } else if let Some(len) = content_length {
        body_slice[..len.min(body_slice.len())].to_vec()
    } else {
        body_slice.to_vec()
    };

    Ok((status, String::from_utf8_lossy(&decoded).into_owned()))
}

fn decode_chunked_body(mut data: &[u8]) -> DockerResult<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let crlf = find_subsequence(data, b"\r\n")
            .ok_or_else(|| DockerError::HttpProtocol("truncated chunked size line".to_string()))?;
        let size_line = std::str::from_utf8(&data[..crlf])
            .map_err(|e| DockerError::HttpProtocol(format!("invalid chunk size header: {e}")))?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(hex_part, 16).map_err(|_| {
            DockerError::HttpProtocol(format!("invalid hex chunk size: {hex_part}"))
        })?;

        data = &data[crlf + 2..];
        if chunk_size == 0 {
            break;
        }
        if data.len() < chunk_size {
            return Err(DockerError::HttpProtocol(
                "chunked body truncated before chunk end".to_string(),
            ));
        }
        out.extend_from_slice(&data[..chunk_size]);
        data = &data[chunk_size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Parses Docker Engine `/containers/json` JSON array.
pub fn parse_containers_json(body: &str) -> DockerResult<Vec<ContainerInfo>> {
    let val: Value = serde_json::from_str(body)?;
    let arr = val.as_array().ok_or_else(|| {
        DockerError::HttpProtocol("expected JSON array for containers".to_string())
    })?;

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let id = item
            .get("Id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let short_id = id.chars().take(12).collect();
        let names = item
            .get("Names")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(|n| n.trim_start_matches('/').to_string())
                    .collect()
            })
            .unwrap_or_default();
        let image = item
            .get("Image")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let state = item
            .get("State")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let status = item
            .get("Status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let created = item.get("Created").and_then(Value::as_i64).unwrap_or(0);
        let ports = item
            .get("Ports")
            .and_then(Value::as_array)
            .map(|ps| {
                ps.iter()
                    .filter_map(|p| {
                        Some(ContainerPort {
                            ip: p.get("IP").and_then(Value::as_str).map(String::from),
                            private_port: p.get("PrivatePort").and_then(Value::as_u64)? as u16,
                            public_port: p
                                .get("PublicPort")
                                .and_then(Value::as_u64)
                                .map(|v| v as u16),
                            protocol: p
                                .get("Type")
                                .and_then(Value::as_str)
                                .unwrap_or("tcp")
                                .to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let labels = parse_string_map(item.get("Labels"));

        out.push(ContainerInfo {
            id,
            short_id,
            names,
            image,
            state,
            status,
            created,
            ports,
            labels,
        });
    }
    Ok(out)
}

/// Parses Docker Engine `/images/json` JSON array.
pub fn parse_images_json(body: &str) -> DockerResult<Vec<ImageInfo>> {
    let val: Value = serde_json::from_str(body)?;
    let arr = val
        .as_array()
        .ok_or_else(|| DockerError::HttpProtocol("expected JSON array for images".to_string()))?;

    Ok(arr
        .iter()
        .map(|item| ImageInfo {
            id: item
                .get("Id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            repo_tags: item
                .get("RepoTags")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default(),
            size_bytes: item.get("Size").and_then(Value::as_i64).unwrap_or(0),
            created: item.get("Created").and_then(Value::as_i64).unwrap_or(0),
        })
        .collect())
}

/// Parses Docker Engine `/volumes` JSON response (`{"Volumes": [...]}`).
pub fn parse_volumes_json(body: &str) -> DockerResult<Vec<VolumeInfo>> {
    let val: Value = serde_json::from_str(body)?;
    let arr = val
        .get("Volumes")
        .and_then(Value::as_array)
        .or_else(|| val.as_array())
        .cloned()
        .unwrap_or_default();

    Ok(arr
        .iter()
        .map(|item| VolumeInfo {
            name: item
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            driver: item
                .get("Driver")
                .and_then(Value::as_str)
                .unwrap_or("local")
                .to_string(),
            mountpoint: item
                .get("Mountpoint")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            labels: parse_string_map(item.get("Labels")),
        })
        .collect())
}

/// Parses Docker Engine `/networks` JSON array.
pub fn parse_networks_json(body: &str) -> DockerResult<Vec<NetworkInfo>> {
    let val: Value = serde_json::from_str(body)?;
    let arr = val
        .as_array()
        .ok_or_else(|| DockerError::HttpProtocol("expected JSON array for networks".to_string()))?;

    Ok(arr
        .iter()
        .map(|item| NetworkInfo {
            id: item
                .get("Id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            name: item
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            driver: item
                .get("Driver")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            scope: item
                .get("Scope")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect())
}

/// Parses Docker Engine `/version` JSON object.
pub fn parse_version_json(body: &str) -> DockerResult<EngineVersionInfo> {
    let val: Value = serde_json::from_str(body)?;
    Ok(EngineVersionInfo {
        version: val
            .get("Version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        api_version: val
            .get("ApiVersion")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        os: val
            .get("Os")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        arch: val
            .get("Arch")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

/// Parses NDJSON or JSON array output from `docker compose ps --format json`.
pub fn parse_compose_ps_json(output: &str) -> DockerResult<Vec<ContainerInfo>> {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let items: Vec<Value> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed)?
    } else {
        trimmed
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<Vec<Value>, _>>()?
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let id = item
            .get("ID")
            .or_else(|| item.get("Id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let short_id = id.chars().take(12).collect();
        let name = item
            .get("Name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let image = item
            .get("Image")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let state = item
            .get("State")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let status = item
            .get("Status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        out.push(ContainerInfo {
            id,
            short_id,
            names: if name.is_empty() {
                Vec::new()
            } else {
                vec![name]
            },
            image,
            state,
            status,
            created: 0,
            ports: Vec::new(),
            labels: BTreeMap::new(),
        });
    }
    Ok(out)
}

/// Parses standard `ls -la` output from inside a container into [`ContainerFileEntry`] items.
pub fn parse_ls_la_output(dir: &str, output: &str) -> Vec<ContainerFileEntry> {
    let base = dir.trim_end_matches('/');
    let mut entries = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("total ") {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 9 {
            continue;
        }
        let perms = cols[0];
        let size = cols[4].parse::<u64>().unwrap_or(0);
        let name = cols[8..].join(" ");
        if name == "." || name == ".." {
            continue;
        }
        let clean_name = name.split(" -> ").next().unwrap_or(&name).to_string();
        let full_path = if base.is_empty() {
            format!("/{clean_name}")
        } else {
            format!("{base}/{clean_name}")
        };
        entries.push(ContainerFileEntry {
            name: clean_name,
            path: full_path,
            is_dir: perms.starts_with('d'),
            size,
            permissions: perms.to_string(),
        });
    }
    entries
}

fn parse_string_map(val: Option<&Value>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(obj) = val.and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                map.insert(k.clone(), s.to_string());
            }
        }
    }
    map
}

fn parse_ndjson_or_array(output: &str) -> DockerResult<Vec<Value>> {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        Ok(serde_json::from_str(trimmed)?)
    } else {
        trimmed
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<Vec<Value>, _>>()
            .map_err(Into::into)
    }
}

/// Parses `docker stats --no-stream --format '{{json .}}'` NDJSON/JSON array output.
pub fn parse_stats_json(output: &str) -> DockerResult<Vec<ContainerStats>> {
    let items = parse_ndjson_or_array(output)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let get_s = |k: &str| {
            item.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        out.push(ContainerStats {
            id: get_s("ID"),
            name: get_s("Name"),
            cpu_perc: get_s("CPUPerc"),
            mem_usage: get_s("MemUsage"),
            mem_perc: get_s("MemPerc"),
            net_io: get_s("NetIO"),
            block_io: get_s("BlockIO"),
            pids: get_s("PIDs"),
        });
    }
    Ok(out)
}

/// Parses `docker ps -a --format '{{json .}}'` fallback output into [`ContainerInfo`].
pub fn parse_cli_ps_json(output: &str) -> DockerResult<Vec<ContainerInfo>> {
    let items = parse_ndjson_or_array(output)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let id = item
            .get("ID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let short_id = id.chars().take(12).collect();
        let names = item
            .get("Names")
            .and_then(Value::as_str)
            .map(|s| {
                s.split(',')
                    .map(|p| p.trim().trim_start_matches('/').to_string())
                    .filter(|p| !p.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let image = item
            .get("Image")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let state = item
            .get("State")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let status = item
            .get("Status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let ports = item
            .get("Ports")
            .and_then(Value::as_str)
            .map(parse_cli_ports_str)
            .unwrap_or_default();
        let mut labels = BTreeMap::new();
        if let Some(lbls) = item.get("Labels").and_then(Value::as_str) {
            for entry in lbls.split(',') {
                if let Some((k, v)) = entry.split_once('=') {
                    labels.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
        out.push(ContainerInfo {
            id,
            short_id,
            names,
            image,
            state,
            status,
            created: 0,
            ports,
            labels,
        });
    }
    Ok(out)
}

fn parse_cli_ports_str(raw: &str) -> Vec<ContainerPort> {
    let mut ports = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some((host, container)) = part.split_once("->") {
            let (priv_str, proto) = container.split_once('/').unwrap_or((container, "tcp"));
            let Ok(private_port) = priv_str.trim().parse::<u16>() else {
                continue;
            };
            let (ip, pub_str) = match host.rsplit_once(':') {
                Some((i, p)) => (Some(i.trim().to_string()), p.trim()),
                None => (None, host.trim()),
            };
            let public_port = pub_str.parse::<u16>().ok();
            ports.push(ContainerPort {
                ip,
                private_port,
                public_port,
                protocol: proto.trim().to_string(),
            });
        } else {
            let (priv_str, proto) = part.split_once('/').unwrap_or((part, "tcp"));
            if let Ok(private_port) = priv_str.trim().parse::<u16>() {
                ports.push(ContainerPort {
                    ip: None,
                    private_port,
                    public_port: None,
                    protocol: proto.trim().to_string(),
                });
            }
        }
    }
    ports
}

/// Parses `docker images --format '{{json .}}'` fallback output into [`ImageInfo`].
pub fn parse_cli_images_json(output: &str) -> DockerResult<Vec<ImageInfo>> {
    let items = parse_ndjson_or_array(output)?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let id = item
            .get("ID")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let repo = item
            .get("Repository")
            .and_then(Value::as_str)
            .unwrap_or("<none>");
        let tag = item.get("Tag").and_then(Value::as_str).unwrap_or("<none>");
        let repo_tags = if repo == "<none>" && tag == "<none>" {
            Vec::new()
        } else {
            vec![format!("{repo}:{tag}")]
        };
        let size_bytes = item
            .get("Size")
            .and_then(Value::as_str)
            .map(parse_human_size_bytes)
            .unwrap_or(0);
        out.push(ImageInfo {
            id,
            repo_tags,
            size_bytes,
            created: 0,
        });
    }
    Ok(out)
}

/// Parses `docker volume ls --format '{{json .}}'` fallback output into [`VolumeInfo`].
pub fn parse_cli_volumes_json(output: &str) -> DockerResult<Vec<VolumeInfo>> {
    let items = parse_ndjson_or_array(output)?;
    Ok(items
        .into_iter()
        .map(|item| VolumeInfo {
            name: item
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            driver: item
                .get("Driver")
                .and_then(Value::as_str)
                .unwrap_or("local")
                .to_string(),
            mountpoint: item
                .get("Mountpoint")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            labels: BTreeMap::new(),
        })
        .collect())
}

/// Parses `docker network ls --format '{{json .}}'` fallback output into [`NetworkInfo`].
pub fn parse_cli_networks_json(output: &str) -> DockerResult<Vec<NetworkInfo>> {
    let items = parse_ndjson_or_array(output)?;
    Ok(items
        .into_iter()
        .map(|item| NetworkInfo {
            id: item
                .get("ID")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            name: item
                .get("Name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            driver: item
                .get("Driver")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            scope: item
                .get("Scope")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect())
}

/// Parses `docker version --format '{{json .}}'` fallback output into [`EngineVersionInfo`].
pub fn parse_cli_version_json(output: &str) -> DockerResult<EngineVersionInfo> {
    let val: Value = serde_json::from_str(output.trim())?;
    let server = val
        .get("Server")
        .or_else(|| val.get("Client"))
        .unwrap_or(&val);
    Ok(EngineVersionInfo {
        version: server
            .get("Version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        api_version: server
            .get("ApiVersion")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        os: server
            .get("Os")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        arch: server
            .get("Arch")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    })
}

/// Parses human-formatted Docker CLI sizes like `"248MB"`, `"1.25GB"`, `"512kB"` into bytes.
pub fn parse_human_size_bytes(raw: &str) -> i64 {
    let s = raw.trim();
    if s.is_empty() {
        return 0;
    }
    let idx = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let num: f64 = s[..idx].trim().parse().unwrap_or(0.0);
    let unit = s[idx..].trim().to_ascii_lowercase();
    let mult = match unit.as_str() {
        "tb" | "tib" => 1_000_000_000_000.0,
        "gb" | "gib" => 1_000_000_000.0,
        "mb" | "mib" => 1_000_000.0,
        "kb" | "kib" => 1_000.0,
        _ => 1.0,
    };
    (num * mult) as i64
}

/// Formats a byte count cleanly for Docker Desktop tables (e.g. `248.4 MB`).
pub fn format_bytes_human(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b >= 1_000_000_000.0 {
        format!("{:.2} GB", b / 1_000_000_000.0)
    } else if b >= 1_000_000.0 {
        format!("{:.1} MB", b / 1_000_000.0)
    } else if b >= 1_000.0 {
        format!("{:.1} KB", b / 1_000.0)
    } else {
        format!("{} B", bytes.max(0))
    }
}
