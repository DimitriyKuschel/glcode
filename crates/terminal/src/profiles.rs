//! Shell profiles (bash, zsh, fish, sh, Docker exec, Kubernetes exec, SSH) and
//! automatic workspace environment activation for `.venv` and `.nvmrc`.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Kind of terminal session backend represented by a `ShellProfile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShellKind {
    Bash,
    Zsh,
    Fish,
    Sh,
    DockerExec {
        container: String,
        shell: String,
        user: Option<String>,
    },
    KubectlExec {
        pod: String,
        namespace: Option<String>,
        container: Option<String>,
        shell: String,
    },
    Ssh {
        target: String,
        port: Option<u16>,
        identity_file: Option<String>,
    },
}

/// Launch specification for an embedded terminal session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellProfile {
    pub id: String,
    pub name: String,
    pub kind: ShellKind,
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

impl ShellProfile {
    /// Creates a local shell profile (e.g. bash, zsh, fish, sh).
    pub fn local(
        kind: ShellKind,
        name: impl Into<String>,
        program: impl Into<String>,
        args: Vec<String>,
    ) -> Self {
        let name = name.into();
        let id = name.to_lowercase().replace(' ', "-");
        Self {
            id,
            name,
            kind,
            program: program.into(),
            args,
            env: BTreeMap::new(),
        }
    }

    /// Creates a profile executing an interactive shell inside a running Docker container.
    pub fn docker_exec(
        container: impl Into<String>,
        shell: impl Into<String>,
        user: Option<String>,
    ) -> Self {
        let container = container.into();
        let shell = shell.into();
        let mut args = vec!["exec".to_string(), "-it".to_string()];
        if let Some(ref u) = user {
            args.push("-u".to_string());
            args.push(u.clone());
        }
        args.push(container.clone());
        args.push(shell.clone());
        Self {
            id: format!("docker-{container}"),
            name: format!("Docker: {container}"),
            kind: ShellKind::DockerExec {
                container,
                shell,
                user,
            },
            program: "docker".to_string(),
            args,
            env: BTreeMap::new(),
        }
    }

    /// Creates a profile executing an interactive shell inside a Kubernetes pod.
    pub fn kubectl_exec(
        pod: impl Into<String>,
        namespace: Option<String>,
        container: Option<String>,
        shell: impl Into<String>,
    ) -> Self {
        let pod = pod.into();
        let shell = shell.into();
        let mut args = vec!["exec".to_string(), "-it".to_string()];
        if let Some(ref ns) = namespace {
            args.push("-n".to_string());
            args.push(ns.clone());
        }
        if let Some(ref c) = container {
            args.push("-c".to_string());
            args.push(c.clone());
        }
        args.push(pod.clone());
        args.push("--".to_string());
        args.push(shell.clone());
        Self {
            id: format!("k8s-{pod}"),
            name: format!("Kubernetes: {pod}"),
            kind: ShellKind::KubectlExec {
                pod,
                namespace,
                container,
                shell,
            },
            program: "kubectl".to_string(),
            args,
            env: BTreeMap::new(),
        }
    }

    /// Creates an interactive SSH terminal profile.
    pub fn ssh(
        target: impl Into<String>,
        port: Option<u16>,
        identity_file: Option<String>,
    ) -> Self {
        let target = target.into();
        let mut args = Vec::new();
        if let Some(p) = port {
            args.push("-p".to_string());
            args.push(p.to_string());
        }
        if let Some(ref id_file) = identity_file {
            args.push("-i".to_string());
            args.push(id_file.clone());
        }
        args.push(target.clone());
        Self {
            id: format!("ssh-{target}"),
            name: format!("SSH: {target}"),
            kind: ShellKind::Ssh {
                target,
                port,
                identity_file,
            },
            program: "ssh".to_string(),
            args,
            env: BTreeMap::new(),
        }
    }

    /// Applies auto-detected workspace `.venv`/`.nvmrc` environment overrides to this profile.
    pub fn with_env_activation(mut self, activation: &EnvActivation) -> Self {
        let base_path = self
            .env
            .get("PATH")
            .cloned()
            .or_else(|| env::var("PATH").ok());
        for (k, v) in activation.build_env_overrides(base_path.as_deref()) {
            self.env.insert(k, v);
        }
        self
    }
}

/// Detects locally installed shells, prioritizing `$SHELL`: POSIX shells (`bash`, `zsh`, `fish`,
/// `sh`) everywhere, and on Windows also `pwsh`, `powershell` and `cmd`, listed first.
pub fn detect_shell_profiles() -> Vec<ShellProfile> {
    let candidates: &[(&str, ShellKind, &[&str])] = &[
        ("Bash", ShellKind::Bash, &["/bin/bash", "/usr/bin/bash"]),
        ("Zsh", ShellKind::Zsh, &["/bin/zsh", "/usr/bin/zsh"]),
        (
            "Fish",
            ShellKind::Fish,
            &["/usr/bin/fish", "/usr/local/bin/fish", "/bin/fish"],
        ),
        ("POSIX sh", ShellKind::Sh, &["/bin/sh", "/usr/bin/sh"]),
    ];

    let default_shell = env::var("SHELL").ok();
    let mut profiles = Vec::new();

    for (name, kind, paths) in candidates {
        let bin_name = match kind {
            ShellKind::Bash => "bash",
            ShellKind::Zsh => "zsh",
            ShellKind::Fish => "fish",
            ShellKind::Sh => "sh",
            _ => continue,
        };
        // Absolute POSIX paths mean nothing on Windows (`/bin/bash` would resolve against the
        // current drive), so there only `PATH` is searched.
        #[cfg(unix)]
        let found = paths
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
            .or_else(|| find_in_path(bin_name));
        #[cfg(not(unix))]
        let found = {
            let _ = paths;
            find_in_path(bin_name)
        };

        if let Some(program) = found {
            profiles.push(ShellProfile::local(
                kind.clone(),
                *name,
                program.to_string_lossy().into_owned(),
                Vec::new(),
            ));
        }
    }

    #[cfg(windows)]
    {
        let windows_shells: &[(&str, &str, &[&str])] = &[
            ("PowerShell 7", "pwsh", &["-NoLogo"]),
            ("Windows PowerShell", "powershell", &["-NoLogo"]),
            ("Command Prompt", "cmd", &[]),
        ];
        let mut native = Vec::new();
        for (name, bin, args) in windows_shells {
            if let Some(program) = find_in_path(bin) {
                native.push(ShellProfile::local(
                    ShellKind::Sh,
                    *name,
                    program.to_string_lossy().into_owned(),
                    args.iter().map(|a| a.to_string()).collect(),
                ));
            }
        }
        if native.is_empty() {
            native.push(ShellProfile::local(
                ShellKind::Sh,
                "Command Prompt",
                env::var("ComSpec")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "cmd.exe".to_string()),
                Vec::new(),
            ));
        }
        native.extend(profiles);
        profiles = native;
    }

    if let Some(ref user_shell) = default_shell {
        if let Some(pos) = profiles.iter().position(|p| p.program == *user_shell) {
            let preferred = profiles.remove(pos);
            profiles.insert(0, preferred);
        }
    }

    profiles
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    glcode_common::find_executable(binary, &[])
}

/// Auto-detected Python virtual environment and Node `.nvmrc` activation settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvActivation {
    pub venv_dir: Option<PathBuf>,
    pub nvm_version: Option<String>,
    pub extra_path_entries: Vec<PathBuf>,
    pub env_vars: BTreeMap<String, String>,
}

impl EnvActivation {
    /// Produces the final environment variable overrides (including prepended `PATH`).
    pub fn build_env_overrides(&self, base_path: Option<&str>) -> BTreeMap<String, String> {
        let mut out = self.env_vars.clone();
        if !self.extra_path_entries.is_empty() {
            let mut segments: Vec<String> = self
                .extra_path_entries
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            if let Some(bp) = base_path {
                if !bp.is_empty() {
                    segments.push(bp.to_string());
                }
            }
            out.insert("PATH".to_string(), segments.join(":"));
        }
        out
    }
}

/// Inspects `workspace_root` for `.venv`/`venv` and `.nvmrc` to auto-activate toolchains in new terminals.
pub fn detect_env_activation(workspace_root: &Path) -> EnvActivation {
    let mut act = EnvActivation::default();

    // 1. Python virtualenv detection (`.venv/bin` or `venv/bin`).
    for candidate in [".venv", "venv"] {
        let venv = workspace_root.join(candidate);
        let bin = venv.join("bin");
        if bin.is_dir() {
            act.venv_dir = Some(venv.clone());
            act.extra_path_entries.push(bin);
            act.env_vars.insert(
                "VIRTUAL_ENV".to_string(),
                venv.to_string_lossy().into_owned(),
            );
            break;
        }
    }

    // 2. Node `.nvmrc` detection (resolving installed nvm node bin directory when available).
    let nvmrc = workspace_root.join(".nvmrc");
    if let Ok(raw) = fs::read_to_string(&nvmrc) {
        let version = raw.trim().to_string();
        if !version.is_empty() {
            act.nvm_version = Some(version.clone());
            act.env_vars
                .insert("GLCODE_NVM_VERSION".to_string(), version.clone());

            if let Some(node_bin) = resolve_nvm_node_bin(&version) {
                act.extra_path_entries.push(node_bin);
            }
        }
    }

    act
}

fn resolve_nvm_node_bin(version: &str) -> Option<PathBuf> {
    let nvm_root = env::var_os("NVM_DIR")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".nvm")))?;
    let versions_dir = nvm_root.join("versions").join("node");

    let normalized = if version.starts_with('v') {
        version.to_string()
    } else {
        format!("v{version}")
    };

    let exact_bin = versions_dir.join(&normalized).join("bin");
    if exact_bin.is_dir() {
        return Some(exact_bin);
    }

    // Prefix match (e.g. `.nvmrc` contains "20" matching "v20.18.0").
    let prefix = format!("{normalized}.");
    let mut matches: Vec<PathBuf> = fs::read_dir(&versions_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == normalized || name.starts_with(&prefix) {
                let bin = entry.path().join("bin");
                if bin.is_dir() {
                    return Some(bin);
                }
            }
            None
        })
        .collect();
    matches.sort();
    matches.pop()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn detects_local_shells_and_builds_remote_profiles() {
        let local = detect_shell_profiles();
        assert!(!local.is_empty(), "expected at least /bin/sh on Unix");
        assert!(local
            .iter()
            .any(|p| p.kind == ShellKind::Sh || p.kind == ShellKind::Bash));

        let docker = ShellProfile::docker_exec("web-app", "/bin/bash", Some("www-data".into()));
        assert_eq!(docker.program, "docker");
        assert_eq!(
            docker.args,
            vec!["exec", "-it", "-u", "www-data", "web-app", "/bin/bash"]
        );

        let k8s =
            ShellProfile::kubectl_exec("api-0", Some("prod".into()), Some("app".into()), "/bin/sh");
        assert_eq!(k8s.program, "kubectl");
        assert_eq!(
            k8s.args,
            vec!["exec", "-it", "-n", "prod", "-c", "app", "api-0", "--", "/bin/sh"]
        );

        let ssh = ShellProfile::ssh(
            "dev@box.internal",
            Some(2222),
            Some("~/.ssh/id_ed25519".into()),
        );
        assert_eq!(ssh.program, "ssh");
        assert_eq!(
            ssh.args,
            vec!["-p", "2222", "-i", "~/.ssh/id_ed25519", "dev@box.internal"]
        );
    }

    #[test]
    fn detects_venv_and_nvmrc_activation() {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = env::temp_dir().join(format!("glcode-term-env-{}-{id}", std::process::id()));
        let venv_bin = root.join(".venv").join("bin");
        fs::create_dir_all(&venv_bin).unwrap();
        fs::write(root.join(".nvmrc"), "20.11.1\n").unwrap();

        let act = detect_env_activation(&root);
        assert_eq!(act.venv_dir, Some(root.join(".venv")));
        assert_eq!(act.nvm_version.as_deref(), Some("20.11.1"));
        assert!(act.extra_path_entries.contains(&venv_bin));

        let env_map = act.build_env_overrides(Some("/usr/bin"));
        assert!(env_map["PATH"].starts_with(&venv_bin.to_string_lossy().into_owned()));
        assert!(env_map["PATH"].ends_with(":/usr/bin"));
        assert_eq!(
            env_map["VIRTUAL_ENV"],
            root.join(".venv").to_string_lossy().into_owned()
        );
        assert_eq!(env_map["GLCODE_NVM_VERSION"], "20.11.1");

        let _ = fs::remove_dir_all(&root);
    }
}
