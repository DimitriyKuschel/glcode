//! Run & Build Configurations (`.glcode/run/*.toml`), rich JetBrains-style template catalog,
//! compound configs, before-launch tasks, `.env` file parsing, and execution with secret masking
//!.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use glcode_common::shell_quote;
use serde::{Deserialize, Serialize};

use crate::project::{ProjectDetection, ProjectKind};
use crate::security::mask_secrets;

/// Metadata describing one built-in JetBrains-style Run/Build Configuration template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunConfigTemplate {
    pub kind: &'static str,
    pub label: &'static str,
    pub group: &'static str,
    pub is_build: bool,
    pub description: &'static str,
}

/// Complete catalog of built-in Build & Run Configuration templates (clean-room).
pub fn builtin_run_templates() -> &'static [RunConfigTemplate] {
    &[
        // Rust / Cargo
        RunConfigTemplate {
            kind: "cargo-build",
            label: "Cargo Build",
            group: "Rust",
            is_build: true,
            description: "Compile Rust crate/workspace with debug or release profile, features, and target triple",
        },
        RunConfigTemplate {
            kind: "cargo-run",
            label: "Cargo Run",
            group: "Rust",
            is_build: false,
            description: "Build and run a Rust binary or example target with program arguments",
        },
        RunConfigTemplate {
            kind: "cargo-test",
            label: "Cargo Test",
            group: "Rust",
            is_build: false,
            description: "Run Rust unit and integration tests via cargo test",
        },
        RunConfigTemplate {
            kind: "cargo-clippy",
            label: "Cargo Clippy / Check",
            group: "Rust",
            is_build: true,
            description: "Static analysis and type checking via cargo clippy or cargo check",
        },
        // Go
        RunConfigTemplate {
            kind: "go-build",
            label: "Go Build",
            group: "Go",
            is_build: true,
            description: "Compile or run Go package/directory/file with GOOS, GOARCH, tags, race detector, and ldflags",
        },
        RunConfigTemplate {
            kind: "go-test",
            label: "Go Test",
            group: "Go",
            is_build: false,
            description: "Run Go tests with verbose, race detector, and coverage flags",
        },
        // JavaScript / TypeScript / Node
        RunConfigTemplate {
            kind: "npm",
            label: "npm / pnpm / yarn / bun",
            group: "JavaScript / Node",
            is_build: true,
            description: "Run package.json scripts or build/test commands with npm, pnpm, yarn, or bun",
        },
        RunConfigTemplate {
            kind: "node",
            label: "Node.js",
            group: "JavaScript / Node",
            is_build: false,
            description: "Execute a JavaScript/TypeScript entrypoint with Node.js",
        },
        // Python
        RunConfigTemplate {
            kind: "python",
            label: "Python",
            group: "Python",
            is_build: false,
            description: "Run a Python script or module (-m) with chosen interpreter",
        },
        RunConfigTemplate {
            kind: "pytest",
            label: "pytest",
            group: "Python",
            is_build: false,
            description: "Run Python tests using pytest",
        },
        // PHP
        RunConfigTemplate {
            kind: "php-script",
            label: "PHP Script",
            group: "PHP",
            is_build: false,
            description: "Execute a PHP CLI script (e.g. artisan, spark, swoole server)",
        },
        RunConfigTemplate {
            kind: "php-server",
            label: "PHP Built-in Web Server",
            group: "PHP",
            is_build: false,
            description: "Start PHP built-in development server (php -S host:port -t docroot)",
        },
        RunConfigTemplate {
            kind: "composer",
            label: "Composer Script",
            group: "PHP",
            is_build: true,
            description: "Run a Composer script or command (composer run / install / dump-autoload)",
        },
        RunConfigTemplate {
            kind: "phpunit",
            label: "PHPUnit",
            group: "PHP",
            is_build: false,
            description: "Run PHPUnit test suite",
        },
        // Java / JVM
        RunConfigTemplate {
            kind: "maven",
            label: "Maven",
            group: "Java / JVM",
            is_build: true,
            description: "Run Maven build goals (clean, package, install, test) with profiles",
        },
        RunConfigTemplate {
            kind: "gradle",
            label: "Gradle",
            group: "Java / JVM",
            is_build: true,
            description: "Run Gradle build tasks (build, assemble, test, bootRun)",
        },
        // C / C++ / Make / CMake
        RunConfigTemplate {
            kind: "make",
            label: "Make",
            group: "Build Systems",
            is_build: true,
            description: "Execute a Makefile target with parallel jobs (-j)",
        },
        RunConfigTemplate {
            kind: "cmake",
            label: "CMake",
            group: "Build Systems",
            is_build: true,
            description: "Build a CMake project target (cmake --build) in Debug/Release configuration",
        },
        // Docker
        RunConfigTemplate {
            kind: "docker-build",
            label: "Docker Build",
            group: "Docker",
            is_build: true,
            description: "Build a Docker image from a Dockerfile with tags and build args",
        },
        RunConfigTemplate {
            kind: "docker-compose",
            label: "Docker Compose",
            group: "Docker",
            is_build: true,
            description: "Build or launch services defined in compose.yaml / docker-compose.yml",
        },
        // General
        RunConfigTemplate {
            kind: "shell",
            label: "Shell Script",
            group: "General",
            is_build: false,
            description: "Execute a shell script file or inline shell commands",
        },
        RunConfigTemplate {
            kind: "compound",
            label: "Compound",
            group: "General",
            is_build: false,
            description: "Execute multiple run/build configurations sequentially",
        },
        RunConfigTemplate {
            kind: "custom",
            label: "Custom Command",
            group: "General",
            is_build: true,
            description: "Execute any arbitrary build tool, compiler, or binary",
        },
    ]
}

pub fn find_run_template(kind: &str) -> Option<&'static RunConfigTemplate> {
    builtin_run_templates().iter().find(|t| t.kind == kind)
}

pub fn template_label(kind: &str) -> &str {
    find_run_template(kind).map(|t| t.label).unwrap_or(kind)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunConfiguration {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub program: String,
    pub args: Vec<String>,
    pub working_dir: String,
    pub env: BTreeMap<String, String>,
    pub env_files: Vec<String>,
    pub before_launch: Vec<String>,
    /// For compound configurations: IDs of child run configurations to execute in order.
    pub compound_members: Vec<String>,
    pub source_file: Option<String>,
    pub source_line: Option<u32>,
    /// Optional inline shell script body (used by `kind == "shell"` when `shell_mode == "text"`).
    pub script_text: Option<String>,
    /// Template-specific structured build/run options (GOOS, profile, features, targets, etc.).
    pub options: BTreeMap<String, String>,
    /// JetBrains "Allow multiple instances".
    pub allow_parallel: bool,
    /// Save inside `.glcode/run/<id>.toml` so the configuration can be shared with the project.
    pub store_as_project_file: bool,
    /// Execute inside the integrated PTY terminal instead of the non-interactive Run console.
    pub open_in_terminal: bool,
    /// Elevate the launched executable with `sudo` (for Go Build, builds as normal user and runs binary with `sudo`).
    pub run_with_sudo: bool,
    /// Whether this configuration is considered a Build configuration (eligible for Build Project / Ctrl+F9).
    pub is_build_target: bool,
}

impl Default for RunConfiguration {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            kind: "custom".to_string(),
            program: String::new(),
            args: Vec::new(),
            working_dir: ".".to_string(),
            env: BTreeMap::new(),
            env_files: Vec::new(),
            before_launch: Vec::new(),
            compound_members: Vec::new(),
            source_file: None,
            source_line: None,
            script_text: None,
            options: BTreeMap::new(),
            allow_parallel: false,
            store_as_project_file: true,
            open_in_terminal: false,
            run_with_sudo: false,
            is_build_target: false,
        }
    }
}

/// Concrete resolved process invocation ready for sync or async streaming execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedInvocation {
    pub step_label: String,
    pub program: String,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub env: BTreeMap<String, String>,
    pub display_command: String,
    pub needs_sudo: bool,
    pub cleanup_file: Option<PathBuf>,
}

impl ResolvedInvocation {
    /// Formats a POSIX shell command suitable for running inside an interactive PTY terminal
    /// (preserves `working_dir`, custom `env` variables, and `sudo -E` when requested).
    pub fn terminal_command(&self) -> String {
        let mut pieces = Vec::new();
        pieces.push(format!(
            "cd {}",
            shell_quote(&self.working_dir.to_string_lossy())
        ));
        let mut cmd_parts = Vec::new();
        if self.needs_sudo {
            cmd_parts.push("sudo".to_string());
            cmd_parts.push("-E".to_string());
        }
        for (k, v) in &self.env {
            if k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !k.is_empty() {
                cmd_parts.push(format!("{k}={}", shell_quote(v)));
            }
        }
        cmd_parts.push(shell_quote(&self.program));
        for a in &self.args {
            cmd_parts.push(shell_quote(a));
        }
        pieces.push(cmd_parts.join(" "));
        pieces.join(" && ")
    }
}

/// Per-user directory (mode `0700`) for temporary build outputs of run configurations.
fn private_build_dir() -> PathBuf {
    let dir = glcode_common::paths::data_file("run-bin").unwrap_or_else(|| {
        std::env::temp_dir().join(format!("glcode-run-bin-{}", std::process::id()))
    });
    let _ = fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    dir
}

/// Writes `steps` into a private (`0600`) temporary shell script that deletes itself when it
/// starts, and returns the command line to type into a terminal (`sh '<script>'`).
///
/// Typing the commands themselves would put every environment value — including secrets
/// merged from `.env` — on screen and into `~/.bash_history`.
pub fn write_terminal_script(steps: &[ResolvedInvocation]) -> std::io::Result<String> {
    let mut script = String::from("#!/bin/sh\nrm -f -- \"$0\"\nset -e\n");
    for step in steps {
        script.push_str(&step.terminal_command());
        script.push('\n');
    }
    let path = std::env::temp_dir().join(format!(
        "glcode-run-{}-{}.sh",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    glcode_common::write_private(&path, script.as_bytes())?;
    Ok(format!("sh {}", shell_quote(&path.to_string_lossy())))
}

impl RunConfiguration {
    /// Creates a new configuration initialized with sensible defaults for `kind`.
    pub fn from_template(kind: &str, name: impl Into<String>) -> Self {
        let name_s = name.into();
        let id = sanitize_config_id(&format!("{kind}-{name_s}"));
        let is_build = find_run_template(kind).is_some_and(|t| t.is_build);
        let mut cfg = Self {
            id,
            name: name_s,
            kind: kind.to_string(),
            working_dir: ".".to_string(),
            store_as_project_file: true,
            is_build_target: is_build,
            ..Self::default()
        };

        match kind {
            "cargo-build" => {
                cfg.options.insert("cargo_cmd".into(), "build".into());
                cfg.options.insert("profile".into(), "debug".into());
            }
            "cargo-run" => {
                cfg.options.insert("cargo_cmd".into(), "run".into());
                cfg.options.insert("profile".into(), "debug".into());
            }
            "cargo-test" => {
                cfg.options.insert("cargo_cmd".into(), "test".into());
                cfg.options.insert("profile".into(), "debug".into());
            }
            "cargo-clippy" => {
                cfg.options.insert("cargo_cmd".into(), "clippy".into());
                cfg.options.insert("all_targets".into(), "true".into());
            }
            "go-build" => {
                cfg.options.insert("go_action".into(), "build".into());
                cfg.options.insert("go_kind".into(), "package".into());
                cfg.options.insert("go_target".into(), ".".into());
                cfg.options
                    .insert("go_run_after_build".into(), "true".into());
            }
            "go-test" => {
                cfg.options.insert("go_action".into(), "test".into());
                cfg.options.insert("go_kind".into(), "package".into());
                cfg.options.insert("go_target".into(), "./...".into());
                cfg.options.insert("go_verbose".into(), "true".into());
            }
            "npm" => {
                cfg.options.insert("npm_pm".into(), "npm".into());
                cfg.options.insert("npm_cmd".into(), "run".into());
                cfg.options.insert("npm_script".into(), "build".into());
            }
            "node" => {
                cfg.options.insert("node_entry".into(), "index.js".into());
            }
            "python" => {
                cfg.options
                    .insert("py_interpreter".into(), "python3".into());
                cfg.options.insert("py_mode".into(), "script".into());
                cfg.options.insert("py_target".into(), "main.py".into());
            }
            "pytest" => {
                cfg.options.insert("py_interpreter".into(), "pytest".into());
                cfg.options.insert("py_target".into(), ".".into());
            }
            "php-script" => {
                cfg.options.insert("php_mode".into(), "script".into());
                cfg.options.insert("php_target".into(), "index.php".into());
            }
            "php-server" => {
                cfg.options.insert("php_mode".into(), "server".into());
                cfg.options
                    .insert("php_target".into(), "127.0.0.1:8080".into());
                cfg.options.insert("php_docroot".into(), "public".into());
            }
            "composer" => {
                cfg.options.insert("php_mode".into(), "composer".into());
                cfg.options.insert("php_target".into(), "test".into());
            }
            "phpunit" => {
                cfg.options.insert("php_mode".into(), "phpunit".into());
                cfg.options
                    .insert("php_target".into(), "vendor/bin/phpunit".into());
            }
            "maven" => {
                cfg.options
                    .insert("maven_goals".into(), "clean package".into());
            }
            "gradle" => {
                cfg.options.insert("gradle_tasks".into(), "build".into());
                cfg.options.insert("gradle_wrapper".into(), "true".into());
            }
            "make" => {
                cfg.options.insert("make_target".into(), "build".into());
            }
            "cmake" => {
                cfg.options.insert("cmake_build_dir".into(), "build".into());
                cfg.options.insert("cmake_config".into(), "Debug".into());
            }
            "docker-build" => {
                cfg.options
                    .insert("docker_file".into(), "Dockerfile".into());
                cfg.options.insert("docker_tag".into(), "app:latest".into());
                cfg.options.insert("docker_context".into(), ".".into());
            }
            "docker-compose" => {
                cfg.options
                    .insert("docker_file".into(), "compose.yaml".into());
                cfg.options
                    .insert("docker_action".into(), "up --build".into());
            }
            "shell" => {
                cfg.options.insert("shell_mode".into(), "text".into());
                cfg.options
                    .insert("shell_interpreter".into(), "/bin/bash".into());
                cfg.script_text = Some("echo \"Build started\"".into());
            }
            "compound" => {}
            _ => {
                cfg.program = String::new();
            }
        }
        cfg.sync_command_from_options();
        cfg
    }

    pub fn opt(&self, key: &str) -> &str {
        self.options.get(key).map(String::as_str).unwrap_or("")
    }

    pub fn opt_bool(&self, key: &str) -> bool {
        matches!(
            self.opt(key).trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }

    /// Returns `true` if this Go Build configuration builds a binary and then runs it
    /// (JetBrains GoLand "Run after build" 2-step workflow).
    pub fn go_runs_after_build(&self) -> bool {
        if self.kind != "go-build" || self.opt("go_action") == "test" {
            return false;
        }
        if self.opt("go_action") == "run" {
            return self.run_with_sudo || !self.opt("go_output_dir").trim().is_empty();
        }
        self.opt_bool("go_run_after_build")
    }

    /// Recomputes `program` and `args` from structured template `options` (for template-managed kinds).
    /// Leaves `"custom"` and `"imported:*"` configs untouched so user-edited raw commands survive intact.
    pub fn sync_command_from_options(&mut self) {
        let split_flags = |s: &str| -> Vec<String> {
            shlex::split(s).unwrap_or_else(|| s.split_whitespace().map(str::to_string).collect())
        };

        match self.kind.as_str() {
            "cargo-build" | "cargo-run" | "cargo-test" | "cargo-clippy" => {
                let cmd = match self.opt("cargo_cmd") {
                    "" => match self.kind.as_str() {
                        "cargo-run" => "run",
                        "cargo-test" => "test",
                        "cargo-clippy" => "clippy",
                        _ => "build",
                    },
                    other => other,
                }
                .to_string();
                let mut args = vec![cmd.clone()];
                if self.opt("profile") == "release" {
                    args.push("--release".into());
                } else if !self.opt("profile").is_empty() && self.opt("profile") != "debug" {
                    args.push("--profile".into());
                    args.push(self.opt("profile").to_string());
                }
                if !self.opt("package").trim().is_empty() {
                    args.push("-p".into());
                    args.push(self.opt("package").trim().to_string());
                }
                if !self.opt("bin").trim().is_empty() {
                    let bin = self.opt("bin").trim();
                    if let Some(ex) = bin.strip_prefix("example:") {
                        args.push("--example".into());
                        args.push(ex.trim().to_string());
                    } else {
                        args.push("--bin".into());
                        args.push(bin.to_string());
                    }
                }
                if self.opt_bool("all_features") {
                    args.push("--all-features".into());
                } else if !self.opt("features").trim().is_empty() {
                    args.push("--features".into());
                    args.push(self.opt("features").trim().to_string());
                }
                if self.opt_bool("all_targets") {
                    args.push("--all-targets".into());
                }
                if !self.opt("target_triple").trim().is_empty() {
                    args.push("--target".into());
                    args.push(self.opt("target_triple").trim().to_string());
                }
                if !self.opt("extra_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("extra_args")));
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.push("--".into());
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.program = "cargo".into();
                self.args = args;
                self.is_build_target = matches!(cmd.as_str(), "build" | "check" | "clippy");
            }
            "go-build" | "go-test" => {
                let action = match self.opt("go_action") {
                    "" => {
                        if self.kind == "go-test" {
                            "test"
                        } else {
                            "build"
                        }
                    }
                    other => other,
                }
                .to_string();
                let mut args = vec![action.clone()];
                if self.opt_bool("go_race") {
                    args.push("-race".into());
                }
                if action == "test" && self.opt_bool("go_verbose") {
                    args.push("-v".into());
                }
                if !self.opt("go_tags").trim().is_empty() {
                    args.push("-tags".into());
                    args.push(self.opt("go_tags").trim().to_string());
                }
                if !self.opt("go_ldflags").trim().is_empty() {
                    args.push("-ldflags".into());
                    args.push(self.opt("go_ldflags").trim().to_string());
                }
                if !self.opt("go_tool_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("go_tool_args")));
                }
                if action == "build" {
                    if !self.opt("go_output").trim().is_empty() {
                        args.push("-o".into());
                        args.push(self.opt("go_output").trim().to_string());
                    } else if !self.opt("go_output_dir").trim().is_empty() {
                        let out_dir = self.opt("go_output_dir").trim().trim_end_matches('/');
                        let bin_name = derive_go_binary_name(self);
                        args.push("-o".into());
                        args.push(format!("{out_dir}/{bin_name}"));
                    }
                }
                if !self.opt("extra_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("extra_args")));
                }
                let kind = self.opt("go_kind").trim();
                let target_raw = self.opt("go_target").trim();
                args.extend(normalize_go_target_args(kind, target_raw, action == "test"));
                if action == "run" && !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.program = "go".into();
                self.args = args;
                self.is_build_target = action == "build" && !self.opt_bool("go_run_after_build");
            }
            "npm" => {
                let pm = match self.opt("npm_pm").trim() {
                    "" => "npm",
                    other => other,
                }
                .to_string();
                let cmd = match self.opt("npm_cmd").trim() {
                    "" => "run",
                    other => other,
                }
                .to_string();
                let is_build = self.opt("npm_script").contains("build") || cmd == "build";
                let mut args = vec![cmd.clone()];
                if !self.opt("npm_script").trim().is_empty() {
                    args.push(self.opt("npm_script").trim().to_string());
                }
                if !self.opt("program_args").trim().is_empty() {
                    if pm == "npm" && cmd == "run" {
                        args.push("--".into());
                    }
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.program = pm;
                self.args = args;
                self.is_build_target = is_build;
            }
            "node" => {
                self.program = "node".into();
                let mut args = Vec::new();
                if !self.opt("node_opts").trim().is_empty() {
                    args.extend(split_flags(self.opt("node_opts")));
                }
                if !self.opt("node_entry").trim().is_empty() {
                    args.push(self.opt("node_entry").trim().to_string());
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.args = args;
            }
            "python" => {
                let py = match self.opt("py_interpreter").trim() {
                    "" => "python3",
                    other => other,
                };
                self.program = py.to_string();
                let mut args = Vec::new();
                if self.opt("py_mode") == "module" {
                    args.push("-m".into());
                }
                if !self.opt("py_target").trim().is_empty() {
                    args.push(self.opt("py_target").trim().to_string());
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.args = args;
            }
            "pytest" => {
                let bin = match self.opt("py_interpreter").trim() {
                    "" => "pytest",
                    other => other,
                };
                self.program = bin.to_string();
                let mut args = Vec::new();
                if !self.opt("py_target").trim().is_empty() {
                    args.push(self.opt("py_target").trim().to_string());
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.args = args;
            }
            "php-script" | "php-server" | "composer" | "phpunit" => {
                let mode = match self.opt("php_mode") {
                    "" => match self.kind.as_str() {
                        "php-server" => "server",
                        "composer" => "composer",
                        "phpunit" => "phpunit",
                        _ => "script",
                    },
                    other => other,
                };
                match mode {
                    "server" => {
                        self.program = "php".into();
                        let addr = match self.opt("php_target").trim() {
                            "" => "127.0.0.1:8080",
                            other => other,
                        };
                        let mut args = vec!["-S".into(), addr.to_string()];
                        if !self.opt("php_docroot").trim().is_empty() {
                            args.push("-t".into());
                            args.push(self.opt("php_docroot").trim().to_string());
                        }
                        if !self.opt("program_args").trim().is_empty() {
                            args.extend(split_flags(self.opt("program_args")));
                        }
                        self.args = args;
                    }
                    "composer" => {
                        self.program = "composer".into();
                        let mut args = Vec::new();
                        if !self.opt("php_target").trim().is_empty() {
                            args.extend(split_flags(self.opt("php_target")));
                        }
                        if !self.opt("program_args").trim().is_empty() {
                            args.extend(split_flags(self.opt("program_args")));
                        }
                        self.args = args;
                    }
                    "phpunit" => {
                        let bin = match self.opt("php_target").trim() {
                            "" => "vendor/bin/phpunit",
                            other => other,
                        };
                        self.program = bin.to_string();
                        self.args = split_flags(self.opt("program_args"));
                    }
                    _ => {
                        self.program = "php".into();
                        let mut args = Vec::new();
                        if !self.opt("php_target").trim().is_empty() {
                            args.push(self.opt("php_target").trim().to_string());
                        }
                        if !self.opt("program_args").trim().is_empty() {
                            args.extend(split_flags(self.opt("program_args")));
                        }
                        self.args = args;
                    }
                }
            }
            "maven" => {
                self.program = "mvn".into();
                let mut args = split_flags(self.opt("maven_goals"));
                if args.is_empty() {
                    args.push("package".into());
                }
                if !self.opt("maven_profiles").trim().is_empty() {
                    args.push("-P".into());
                    args.push(self.opt("maven_profiles").trim().to_string());
                }
                if self.opt_bool("maven_skip_tests") {
                    args.push("-DskipTests".into());
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.args = args;
                self.is_build_target = true;
            }
            "gradle" => {
                self.program = if self.opt_bool("gradle_wrapper") {
                    "./gradlew".into()
                } else {
                    "gradle".into()
                };
                let mut args = split_flags(self.opt("gradle_tasks"));
                if args.is_empty() {
                    args.push("build".into());
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.args = args;
                self.is_build_target = true;
            }
            "make" => {
                self.program = "make".into();
                let mut args = Vec::new();
                if !self.opt("make_file").trim().is_empty() {
                    args.push("-f".into());
                    args.push(self.opt("make_file").trim().to_string());
                }
                if !self.opt("make_jobs").trim().is_empty() {
                    args.push(format!("-j{}", self.opt("make_jobs").trim()));
                }
                if !self.opt("make_target").trim().is_empty() {
                    args.extend(split_flags(self.opt("make_target")));
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.args = args;
                self.is_build_target = true;
            }
            "cmake" => {
                self.program = "cmake".into();
                let build_dir = match self.opt("cmake_build_dir").trim() {
                    "" => "build",
                    other => other,
                };
                let mut args = vec!["--build".into(), build_dir.to_string()];
                if !self.opt("cmake_config").trim().is_empty() {
                    args.push("--config".into());
                    args.push(self.opt("cmake_config").trim().to_string());
                }
                if !self.opt("cmake_target").trim().is_empty() {
                    args.push("--target".into());
                    args.push(self.opt("cmake_target").trim().to_string());
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.args = args;
                self.is_build_target = true;
            }
            "docker-build" => {
                self.program = "docker".into();
                let mut args = vec!["build".into()];
                if !self.opt("docker_file").trim().is_empty() {
                    args.push("-f".into());
                    args.push(self.opt("docker_file").trim().to_string());
                }
                if !self.opt("docker_tag").trim().is_empty() {
                    args.push("-t".into());
                    args.push(self.opt("docker_tag").trim().to_string());
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                let ctx = match self.opt("docker_context").trim() {
                    "" => ".",
                    other => other,
                };
                args.push(ctx.to_string());
                self.args = args;
                self.is_build_target = true;
            }
            "docker-compose" => {
                self.program = "docker".into();
                let mut args = vec!["compose".into()];
                if !self.opt("docker_file").trim().is_empty() {
                    args.push("-f".into());
                    args.push(self.opt("docker_file").trim().to_string());
                }
                let act = match self.opt("docker_action").trim() {
                    "" => "up --build",
                    other => other,
                }
                .to_string();
                args.extend(split_flags(&act));
                if !self.opt("docker_tag").trim().is_empty() {
                    args.extend(split_flags(self.opt("docker_tag")));
                }
                if !self.opt("program_args").trim().is_empty() {
                    args.extend(split_flags(self.opt("program_args")));
                }
                self.program = "docker".into();
                self.args = args;
                self.is_build_target = act.contains("build");
            }
            "shell" => {
                let interp = match self.opt("shell_interpreter").trim() {
                    "" => "/bin/sh",
                    other => other,
                };
                self.program = interp.to_string();
                if self.opt("shell_mode") == "file" && !self.opt("shell_file").trim().is_empty() {
                    let mut args = vec![self.opt("shell_file").trim().to_string()];
                    if !self.opt("program_args").trim().is_empty() {
                        args.extend(split_flags(self.opt("program_args")));
                    }
                    self.args = args;
                } else {
                    let body = self.script_text.clone().unwrap_or_default();
                    if !body.trim().is_empty() {
                        self.args = vec!["-c".into(), body];
                    }
                }
            }
            "compound" => {
                self.program.clear();
                self.args.clear();
            }
            _ => {}
        }
    }

    /// Resolves the final executable, arguments, merged environment (`.env` files + template env +
    /// explicit `env`), working directory, and human-readable command preview string.
    pub fn resolved_invocation(&self, workspace_root: &Path) -> ResolvedInvocation {
        let mut env_vars = BTreeMap::new();
        for ef in &self.env_files {
            if let Ok(raw) = fs::read_to_string(workspace_root.join(ef)) {
                env_vars.extend(parse_env_file(&raw));
            }
        }
        // Template-derived environment variables (Go cross-compilation, Node options).
        if matches!(self.kind.as_str(), "go-build" | "go-test") {
            let goos = self.opt("goos").trim();
            if !goos.is_empty() {
                env_vars.insert("GOOS".into(), goos.to_string());
            }
            let goarch = self.opt("goarch").trim();
            if !goarch.is_empty() {
                env_vars.insert("GOARCH".into(), goarch.to_string());
            }
        }
        if self.kind == "npm" && !self.opt("node_opts").trim().is_empty() {
            env_vars.insert(
                "NODE_OPTIONS".into(),
                self.opt("node_opts").trim().to_string(),
            );
        }
        env_vars.extend(self.env.clone());

        let cwd = resolve_working_dir(workspace_root, &self.working_dir);
        let display_command = self.command_preview();
        ResolvedInvocation {
            step_label: self.name.clone(),
            program: self.program.clone(),
            args: self.args.clone(),
            working_dir: cwd,
            env: env_vars,
            display_command,
            needs_sudo: self.run_with_sudo,
            cleanup_file: None,
        }
    }

    /// Resolves this configuration into 1 or 2 concrete execution steps.
    ///
    /// For GoLand-style `go-build` with `go_run_after_build = true`, returns:
    ///   1. `go build -o <binary> <flags> <target>` (run as normal user from Go module root)
    ///   2. `[sudo] <binary> <program_args>` (run from `working_dir` with merged `.env` + `env`)
    pub fn resolve_steps(&self, workspace_root: &Path) -> Vec<ResolvedInvocation> {
        if !self.go_runs_after_build() {
            return vec![self.resolved_invocation(workspace_root)];
        }

        let mut base_env = BTreeMap::new();
        for ef in &self.env_files {
            if let Ok(raw) = fs::read_to_string(workspace_root.join(ef)) {
                base_env.extend(parse_env_file(&raw));
            }
        }
        base_env.extend(self.env.clone());

        let mut build_env = base_env.clone();
        let goos = self.opt("goos").trim();
        if !goos.is_empty() {
            build_env.insert("GOOS".into(), goos.to_string());
        }
        let goarch = self.opt("goarch").trim();
        if !goarch.is_empty() {
            build_env.insert("GOARCH".into(), goarch.to_string());
        }

        // Determine compiled binary destination: explicit `-o`, `Output directory`, or temp file.
        let (bin_path, cleanup_file) = if !self.opt("go_output").trim().is_empty() {
            let p = Path::new(self.opt("go_output").trim());
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                workspace_root.join(p)
            };
            (abs, None)
        } else if !self.opt("go_output_dir").trim().is_empty() {
            let dir_p = Path::new(self.opt("go_output_dir").trim());
            let abs_dir = if dir_p.is_absolute() {
                dir_p.to_path_buf()
            } else {
                workspace_root.join(dir_p)
            };
            let bin_name = derive_go_binary_name(self);
            (abs_dir.join(bin_name), None)
        } else {
            let bin_name = format!(
                "glcode_go_{}_{}",
                sanitize_config_id(if self.id.is_empty() {
                    &self.name
                } else {
                    &self.id
                }),
                std::process::id()
            );
            let ext = if goos == "windows" { ".exe" } else { "" };
            // Not the shared /tmp: a predictable path there can be replaced by another local
            // user between `go build` and the (possibly `sudo -E`) run.
            let abs = private_build_dir().join(format!("{bin_name}{ext}"));
            (abs.clone(), Some(abs))
        };

        let split_flags = |s: &str| -> Vec<String> {
            shlex::split(s).unwrap_or_else(|| s.split_whitespace().map(str::to_string).collect())
        };

        let mut build_args = vec!["build".to_string()];
        if self.opt_bool("go_race") {
            build_args.push("-race".into());
        }
        if !self.opt("go_tags").trim().is_empty() {
            build_args.push("-tags".into());
            build_args.push(self.opt("go_tags").trim().to_string());
        }
        if !self.opt("go_ldflags").trim().is_empty() {
            build_args.push("-ldflags".into());
            build_args.push(self.opt("go_ldflags").trim().to_string());
        }
        if !self.opt("go_tool_args").trim().is_empty() {
            build_args.extend(split_flags(self.opt("go_tool_args")));
        }
        if !self.opt("extra_args").trim().is_empty() {
            build_args.extend(split_flags(self.opt("extra_args")));
        }
        build_args.push("-o".into());
        build_args.push(bin_path.to_string_lossy().to_string());
        build_args.extend(normalize_go_target_args(
            self.opt("go_kind").trim(),
            self.opt("go_target").trim(),
            false,
        ));

        let run_cwd = resolve_working_dir(workspace_root, &self.working_dir);
        // Run `go build` from Go module root (preferring `workspace_root` when `go.mod` is there)
        // so package paths like `gitlab.etech.pw/.../cmd/app` resolve even if Working Directory differs.
        let build_cwd = if workspace_root.join("go.mod").is_file() {
            workspace_root.to_path_buf()
        } else if run_cwd.join("go.mod").is_file() {
            run_cwd.clone()
        } else {
            workspace_root.to_path_buf()
        };

        let build_display = {
            let mut p = Vec::new();
            if !goos.is_empty() {
                p.push(format!("GOOS={goos}"));
            }
            if !goarch.is_empty() {
                p.push(format!("GOARCH={goarch}"));
            }
            p.push("go".to_string());
            for a in &build_args {
                p.push(shell_quote(a));
            }
            p.join(" ")
        };

        let run_args = if self.opt("program_args").trim().is_empty() {
            Vec::new()
        } else {
            split_flags(self.opt("program_args"))
        };
        let run_program = bin_path.to_string_lossy().to_string();
        let run_display = {
            let mut p = Vec::new();
            if self.run_with_sudo {
                p.push("sudo".to_string());
            }
            p.push(shell_quote(&run_program));
            for a in &run_args {
                p.push(shell_quote(a));
            }
            p.join(" ")
        };

        vec![
            ResolvedInvocation {
                step_label: format!("Build {}", self.name),
                program: "go".to_string(),
                args: build_args,
                working_dir: build_cwd,
                env: build_env,
                display_command: build_display,
                needs_sudo: false,
                cleanup_file: None,
            },
            ResolvedInvocation {
                step_label: format!("Run {}", self.name),
                program: run_program,
                args: run_args,
                working_dir: run_cwd,
                env: base_env,
                display_command: run_display,
                needs_sudo: self.run_with_sudo,
                cleanup_file,
            },
        ]
    }

    /// Formats a clean single-line shell command preview (used in the Edit Configurations dialog).
    pub fn command_preview(&self) -> String {
        if self.kind == "compound" || !self.compound_members.is_empty() {
            if self.compound_members.is_empty() {
                return "(compound: no members selected)".into();
            }
            return format!("Compound: {}", self.compound_members.join(" -> "));
        }
        if self.program.trim().is_empty() {
            return "(no command configured)".into();
        }
        let mut parts = Vec::new();
        if matches!(self.kind.as_str(), "go-build" | "go-test") {
            if !self.opt("goos").trim().is_empty() {
                parts.push(format!("GOOS={}", self.opt("goos").trim()));
            }
            if !self.opt("goarch").trim().is_empty() {
                parts.push(format!("GOARCH={}", self.opt("goarch").trim()));
            }
        }
        if self.run_with_sudo && !self.go_runs_after_build() {
            parts.push("sudo".to_string());
        }
        parts.push(shell_quote(&self.program));
        for a in &self.args {
            parts.push(shell_quote(a));
        }
        let mut line = parts.join(" ");
        if self.go_runs_after_build() {
            let bin_label = if !self.opt("go_output").trim().is_empty() {
                self.opt("go_output").trim().to_string()
            } else if !self.opt("go_output_dir").trim().is_empty() {
                format!(
                    "{}/{}",
                    self.opt("go_output_dir").trim().trim_end_matches('/'),
                    derive_go_binary_name(self)
                )
            } else {
                format!("<tmp>/{}", derive_go_binary_name(self))
            };
            let sudo_prefix = if self.run_with_sudo { "sudo " } else { "" };
            let prog_args = self.opt("program_args").trim();
            if prog_args.is_empty() {
                line.push_str(&format!(" && {sudo_prefix}{}", shell_quote(&bin_label)));
            } else {
                line.push_str(&format!(
                    " && {sudo_prefix}{} {prog_args}",
                    shell_quote(&bin_label)
                ));
            }
        }
        line
    }
}

fn resolve_working_dir(workspace_root: &Path, working_dir: &str) -> PathBuf {
    if working_dir.trim().is_empty() || working_dir.trim() == "." {
        workspace_root.to_path_buf()
    } else {
        let p = Path::new(working_dir.trim());
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            workspace_root.join(p)
        }
    }
}

fn derive_go_binary_name(cfg: &RunConfiguration) -> String {
    let target = cfg.opt("go_target").trim().trim_end_matches('/');
    let raw = target
        .rsplit('/')
        .find(|seg| !seg.is_empty() && *seg != "." && *seg != "...")
        .map(|seg| seg.strip_suffix(".go").unwrap_or(seg))
        .unwrap_or_else(|| {
            if cfg.name.trim().is_empty() {
                "app"
            } else {
                cfg.name.trim()
            }
        });
    let safe = sanitize_config_id(raw);
    if cfg.opt("goos").trim() == "windows" {
        format!("{safe}.exe")
    } else {
        safe
    }
}

fn normalize_go_target_args(kind: &str, target_raw: &str, is_test: bool) -> Vec<String> {
    if target_raw.is_empty() {
        return vec![if is_test { "./...".into() } else { ".".into() }];
    }
    match kind {
        "file" => shlex::split(target_raw)
            .unwrap_or_else(|| target_raw.split_whitespace().map(str::to_string).collect()),
        "directory" => {
            let trimmed = target_raw.trim_end_matches('/');
            if trimmed.is_empty() || trimmed == "." {
                vec![".".into()]
            } else if trimmed.starts_with("./")
                || trimmed.starts_with("../")
                || trimmed.starts_with('/')
            {
                vec![trimmed.to_string()]
            } else {
                vec![format!("./{trimmed}")]
            }
        }
        _ => vec![target_raw.to_string()],
    }
}

/// Reads `go.mod` module path and discovers executable Go `main` packages under `cmd/*` and root.
/// Returns `(module_path, Vec<(rel_dir, full_package_or_rel_dir)>)`.
pub fn discover_go_main_packages(workspace_root: &Path) -> (Option<String>, Vec<(String, String)>) {
    let module_path = fs::read_to_string(workspace_root.join("go.mod"))
        .ok()
        .and_then(|raw| {
            raw.lines().find_map(|line| {
                let t = line.trim();
                let rest = t.strip_prefix("module ")?;
                let mod_name = rest.split_whitespace().next()?.trim_matches('"');
                if mod_name.is_empty() {
                    None
                } else {
                    Some(mod_name.to_string())
                }
            })
        });

    let mut mains = Vec::new();
    let dir_has_package_main = |dir: &Path| -> bool {
        let Ok(rd) = fs::read_dir(dir) else {
            return false;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("go")
                && !p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("_test.go"))
            {
                if let Ok(src) = fs::read_to_string(&p) {
                    if src.lines().take(40).any(|l| l.trim() == "package main") {
                        return true;
                    }
                }
            }
        }
        false
    };

    // Scan `cmd/<subpkg>` directories (standard Go layout: cmd/app, cmd/server, etc.)
    let cmd_dir = workspace_root.join("cmd");
    if cmd_dir.is_dir() {
        if let Ok(rd) = fs::read_dir(&cmd_dir) {
            let mut subdirs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            subdirs.sort();
            for sub in subdirs {
                if dir_has_package_main(&sub) {
                    if let Some(name) = sub.file_name().and_then(|n| n.to_str()) {
                        let rel = format!("cmd/{name}");
                        let pkg = match module_path.as_deref() {
                            Some(m) => format!("{m}/{rel}"),
                            None => format!("./{rel}"),
                        };
                        mains.push((rel, pkg));
                    }
                }
            }
        }
    }

    // Also check root directory `package main`
    if dir_has_package_main(workspace_root) {
        let pkg = module_path.clone().unwrap_or_else(|| ".".to_string());
        mains.push((".".to_string(), pkg));
    }

    (module_path, mains)
}

pub fn sanitize_config_id(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while out.contains("--") {
        out = out.replace("--", "-");
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "config".into()
    } else {
        trimmed
    }
}

pub fn generate_unique_config_id(base: &str, existing: &[RunConfiguration]) -> String {
    let slug = sanitize_config_id(base);
    if !existing.iter().any(|c| c.id == slug) {
        return slug;
    }
    for n in 2..1000 {
        let candidate = format!("{slug}-{n}");
        if !existing.iter().any(|c| c.id == candidate) {
            return candidate;
        }
    }
    format!("{slug}-{}", std::process::id())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOutput {
    pub config_id: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub elapsed_ms: u64,
}

/// Loads all `.glcode/run/*.toml` run configurations from `workspace_root`.
pub fn load_run_configs(workspace_root: &Path) -> Vec<RunConfiguration> {
    let dir = workspace_root.join(".glcode/run");
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut configs = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("toml") {
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(cfg) = toml::from_str::<RunConfiguration>(&raw) {
                    configs.push(cfg);
                }
            }
        }
    }
    configs.sort_by(|a, b| a.name.cmp(&b.name));
    configs
}

fn config_file_stem(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Saves a `RunConfiguration` to `.glcode/run/<safe_id>.toml`.
pub fn save_run_config(workspace_root: &Path, cfg: &RunConfiguration) -> io::Result<()> {
    let dir = workspace_root.join(".glcode/run");
    fs::create_dir_all(&dir)?;
    let safe_name = config_file_stem(&cfg.id);
    let body =
        toml::to_string_pretty(cfg).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(dir.join(format!("{safe_name}.toml")), body)
}

/// Deletes a persisted run configuration by `id` from `.glcode/run/`.
pub fn delete_run_config(workspace_root: &Path, id: &str) -> io::Result<bool> {
    let dir = workspace_root.join(".glcode/run");
    let direct = dir.join(format!("{}.toml", config_file_stem(id)));
    if direct.is_file() {
        fs::remove_file(&direct)?;
        return Ok(true);
    }
    let Ok(rd) = fs::read_dir(&dir) else {
        return Ok(false);
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.extension().and_then(|e| e.to_str()) == Some("toml") {
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(cfg) = toml::from_str::<RunConfiguration>(&raw) {
                    if cfg.id == id {
                        fs::remove_file(&p)?;
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

/// Auto-discovers ready-to-use Build, Run, and Test configurations from project manifests
/// (`Cargo.toml`, `go.mod`, `package.json`, `Makefile`, `CMakeLists.txt`, `pom.xml`, `build.gradle`,
/// `composer.json`, `pyproject.toml`, `Dockerfile`, `compose.yaml`).
pub fn auto_discover_run_configs(
    workspace_root: &Path,
    detection: &ProjectDetection,
) -> Vec<RunConfiguration> {
    let mut out: Vec<RunConfiguration> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut push_unique = |cfg: RunConfiguration| {
        if seen_ids.insert(cfg.id.clone()) {
            out.push(cfg);
        }
    };

    if detection.kinds.contains(&ProjectKind::Rust) {
        let mut build_dbg = RunConfiguration::from_template("cargo-build", "Cargo Build (Debug)");
        build_dbg.id = "auto:cargo-build-debug".into();
        push_unique(build_dbg);

        let mut build_rel = RunConfiguration::from_template("cargo-build", "Cargo Build (Release)");
        build_rel.id = "auto:cargo-build-release".into();
        build_rel.options.insert("profile".into(), "release".into());
        build_rel.sync_command_from_options();
        push_unique(build_rel);

        let mut run = RunConfiguration::from_template("cargo-run", "Cargo Run");
        run.id = "auto:cargo-run".into();
        push_unique(run);

        let mut test = RunConfiguration::from_template("cargo-test", "Cargo Test");
        test.id = "auto:cargo-test".into();
        push_unique(test);

        let mut clippy = RunConfiguration::from_template("cargo-clippy", "Cargo Clippy");
        clippy.id = "auto:cargo-clippy".into();
        push_unique(clippy);
    }

    if detection.kinds.contains(&ProjectKind::Go) {
        let (_, go_mains) = discover_go_main_packages(workspace_root);
        if go_mains.is_empty() {
            let mut build = RunConfiguration::from_template("go-build", "Go Build");
            build.id = "auto:go-build".into();
            build.options.insert("go_target".into(), "./...".into());
            build
                .options
                .insert("go_run_after_build".into(), "false".into());
            build.sync_command_from_options();
            push_unique(build);
        } else {
            for (rel_dir, pkg_path) in go_mains {
                let mut cfg =
                    RunConfiguration::from_template("go-build", format!("go build {pkg_path}"));
                cfg.id = format!("auto:go-build-{}", sanitize_config_id(&rel_dir));
                cfg.options.insert("go_kind".into(), "package".into());
                cfg.options.insert("go_target".into(), pkg_path);
                cfg.options
                    .insert("go_run_after_build".into(), "true".into());
                cfg.working_dir = ".".into();
                cfg.sync_command_from_options();
                push_unique(cfg);
            }
        }

        let mut race_test = RunConfiguration::from_template("go-test", "Go Test (-race)");
        race_test.id = "auto:go-test-race".into();
        race_test.options.insert("go_race".into(), "true".into());
        race_test.sync_command_from_options();
        push_unique(race_test);
    }

    if detection.kinds.contains(&ProjectKind::NodeTs) {
        for script in detection
            .scripts
            .iter()
            .filter(|s| s.source == "package.json")
        {
            let pm = script
                .command
                .first()
                .cloned()
                .unwrap_or_else(|| "npm".into());
            let sname = script
                .command
                .get(2)
                .cloned()
                .unwrap_or_else(|| script.name.clone());
            let mut cfg = RunConfiguration::from_template("npm", &script.name);
            cfg.id = format!("auto:{}", script.id);
            cfg.options.insert("npm_pm".into(), pm);
            cfg.options.insert("npm_cmd".into(), "run".into());
            cfg.options.insert("npm_script".into(), sname);
            cfg.sync_command_from_options();
            push_unique(cfg);
        }
    }

    if detection.kinds.contains(&ProjectKind::Python) {
        let mut pt = RunConfiguration::from_template("pytest", "pytest");
        pt.id = "auto:pytest".into();
        push_unique(pt);
    }

    if detection.kinds.contains(&ProjectKind::Php) {
        for script in detection
            .scripts
            .iter()
            .filter(|s| s.source == "composer.json")
        {
            let sname = script
                .command
                .get(1)
                .cloned()
                .unwrap_or_else(|| script.name.clone());
            let mut cfg = RunConfiguration::from_template("composer", &script.name);
            cfg.id = format!("auto:{}", script.id);
            cfg.options.insert("php_target".into(), sname);
            cfg.sync_command_from_options();
            push_unique(cfg);
        }
        if workspace_root.join("vendor/bin/phpunit").exists() {
            let mut pu = RunConfiguration::from_template("phpunit", "PHPUnit");
            pu.id = "auto:phpunit".into();
            push_unique(pu);
        }
        let mut srv = RunConfiguration::from_template("php-server", "PHP Built-in Server");
        srv.id = "auto:php-server".into();
        push_unique(srv);
    }

    if detection.kinds.contains(&ProjectKind::JavaMaven) {
        let mut pkg = RunConfiguration::from_template("maven", "Maven Package");
        pkg.id = "auto:maven-package".into();
        pkg.options
            .insert("maven_goals".into(), "clean package".into());
        pkg.sync_command_from_options();
        push_unique(pkg);

        let mut tst = RunConfiguration::from_template("maven", "Maven Test");
        tst.id = "auto:maven-test".into();
        tst.options.insert("maven_goals".into(), "test".into());
        tst.is_build_target = false;
        tst.sync_command_from_options();
        push_unique(tst);
    }

    if detection.kinds.contains(&ProjectKind::JavaGradle) {
        let has_wrapper = workspace_root.join("gradlew").exists();
        let mut b = RunConfiguration::from_template("gradle", "Gradle Build");
        b.id = "auto:gradle-build".into();
        b.options
            .insert("gradle_wrapper".into(), has_wrapper.to_string());
        b.sync_command_from_options();
        push_unique(b);
    }

    if workspace_root.join("CMakeLists.txt").exists() {
        let mut cm = RunConfiguration::from_template("cmake", "CMake Build");
        cm.id = "auto:cmake-build".into();
        push_unique(cm);
    }

    for script in detection.scripts.iter().filter(|s| s.source == "Makefile") {
        let target = script.command.get(1).cloned().unwrap_or_default();
        let mut cfg = RunConfiguration::from_template("make", &script.name);
        cfg.id = format!("auto:{}", script.id);
        cfg.options.insert("make_target".into(), target);
        cfg.sync_command_from_options();
        push_unique(cfg);
    }

    if workspace_root.join("Dockerfile").exists() {
        let mut d = RunConfiguration::from_template("docker-build", "Docker Build");
        d.id = "auto:docker-build".into();
        d.options.insert(
            "docker_tag".into(),
            format!("{}:latest", sanitize_config_id(&detection.name)),
        );
        d.sync_command_from_options();
        push_unique(d);
    }

    if detection.kinds.contains(&ProjectKind::DockerCompose) {
        let compose_file = [
            "compose.yaml",
            "compose.yml",
            "docker-compose.yaml",
            "docker-compose.yml",
        ]
        .iter()
        .find(|f| workspace_root.join(f).exists())
        .copied()
        .unwrap_or("compose.yaml");
        let mut dc = RunConfiguration::from_template("docker-compose", "Docker Compose Up");
        dc.id = "auto:docker-compose-up".into();
        dc.options.insert("docker_file".into(), compose_file.into());
        dc.options
            .insert("docker_action".into(), "up --build".into());
        dc.sync_command_from_options();
        push_unique(dc);
    }

    out
}

/// Parses `.env` files (`KEY=VALUE`, quoted values, `#` comments).
///
/// Delegates to the shared parser so Run Configurations and database auto-discovery read the
/// same `.env` the same way (inline comments, escapes, multi-line quoted values).
pub fn parse_env_file(content: &str) -> BTreeMap<String, String> {
    glcode_common::parse_dotenv(content)
}

/// Parses environment variables written either as newline-separated `KEY=VALUE` pairs or
/// semicolon-separated `KEY1=VAL1;KEY2=VAL2` (JetBrains style).
pub fn parse_env_entries(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        // `A=1;B=2` (JetBrains style) is split on `;` only when every part is an assignment
        // to a valid variable name: `JAVA_OPTS=-Da=1;-Db=2` is one value containing `;`.
        let parts: Vec<&str> = line.split(';').collect();
        let split = parts.len() > 1 && parts.iter().all(|p| is_env_assignment(p.trim()));
        let parts = if split { parts } else { vec![line] };
        for part in parts {
            let trimmed = part.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                if !key.is_empty() {
                    map.insert(key.to_string(), v.trim().to_string());
                }
            }
        }
    }
    map
}

fn is_env_assignment(part: &str) -> bool {
    let Some((key, _)) = part.split_once('=') else {
        return part.is_empty();
    };
    let key = key.trim();
    key.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// Formats environment variables for editing inside the Run Configurations dialog.
pub fn format_env_entries(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Expands a `RunConfiguration` (including `before_launch` and `compound_members`, guarding against cycles)
/// into the flat ordered list of leaf configurations to execute.
pub fn flatten_execution_plan(
    cfg: &RunConfiguration,
    all_configs: &[RunConfiguration],
) -> Vec<RunConfiguration> {
    let mut plan = Vec::new();
    let mut visiting = HashSet::new();
    flatten_inner(cfg, all_configs, &mut visiting, &mut plan);
    plan
}

fn flatten_inner(
    cfg: &RunConfiguration,
    all_configs: &[RunConfiguration],
    visiting: &mut HashSet<String>,
    out: &mut Vec<RunConfiguration>,
) {
    if !visiting.insert(cfg.id.clone()) {
        return;
    }
    for dep_id in &cfg.before_launch {
        if let Some(dep) = all_configs.iter().find(|c| &c.id == dep_id) {
            flatten_inner(dep, all_configs, visiting, out);
        }
    }
    if cfg.kind == "compound" || !cfg.compound_members.is_empty() {
        for member_id in &cfg.compound_members {
            if let Some(member) = all_configs.iter().find(|c| &c.id == member_id) {
                flatten_inner(member, all_configs, visiting, out);
            }
        }
    } else {
        out.push(cfg.clone());
    }
    visiting.remove(&cfg.id);
}

/// Executes a `RunConfiguration` (including `.env` loading, `before_launch`, and compound members).
pub fn execute_run_config(
    workspace_root: &Path,
    cfg: &RunConfiguration,
    all_configs: &[RunConfiguration],
) -> io::Result<Vec<RunOutput>> {
    let plan = flatten_execution_plan(cfg, all_configs);
    let mut results = Vec::new();

    for step in plan {
        let sub_steps = step.resolve_steps(workspace_root);
        let mut failed = false;
        for inv in sub_steps {
            if inv.program.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("run config `{}` has empty program", step.id),
                ));
            }
            if let Some(parent) = inv.cleanup_file.as_ref().and_then(|p| p.parent()) {
                let _ = fs::create_dir_all(parent);
            }
            let t0 = Instant::now();
            let (prog, args): (&str, Vec<String>) = if inv.needs_sudo {
                let mut a = vec!["-E".to_string(), inv.program.clone()];
                a.extend(inv.args.clone());
                ("sudo", a)
            } else {
                (inv.program.as_str(), inv.args.clone())
            };
            let out = Command::new(prog)
                .args(&args)
                .current_dir(&inv.working_dir)
                .envs(&inv.env)
                .output()?;

            if let Some(ref tmp) = inv.cleanup_file {
                let _ = fs::remove_file(tmp);
            }

            let code = out.status.code().unwrap_or(-1);
            results.push(RunOutput {
                config_id: step.id.clone(),
                exit_code: code,
                stdout: mask_secrets(&String::from_utf8_lossy(&out.stdout)),
                stderr: mask_secrets(&String::from_utf8_lossy(&out.stderr)),
                elapsed_ms: t0.elapsed().as_millis() as u64,
            });
            if code != 0 {
                failed = true;
                break;
            }
        }
        if failed {
            break;
        }
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_env_saves_toml_and_executes_compound_config() {
        let tmp = std::env::temp_dir().join(format!("glcode-run-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(
            tmp.join(".env"),
            "GREETING=\"hello_glcode\"\nAPI_TOKEN=glpat-secret123456789\n",
        )
        .unwrap();

        #[cfg(unix)]
        let (shell_program, shell_args) = (
            "/bin/sh",
            vec!["-c".to_string(), "echo $GREETING $API_TOKEN".to_string()],
        );
        #[cfg(windows)]
        let (shell_program, shell_args) = (
            "cmd.exe",
            vec!["/C".to_string(), "echo %GREETING% %API_TOKEN%".to_string()],
        );

        let step = RunConfiguration {
            id: "echo-env".into(),
            name: "Echo Env".into(),
            kind: "shell".into(),
            program: shell_program.into(),
            args: shell_args,
            working_dir: ".".into(),
            env: BTreeMap::new(),
            env_files: vec![".env".into()],
            before_launch: vec![],
            compound_members: vec![],
            source_file: None,
            source_line: None,
            ..RunConfiguration::default()
        };
        save_run_config(&tmp, &step).unwrap();
        let loaded = load_run_configs(&tmp);
        assert_eq!(loaded.len(), 1);

        let res = execute_run_config(&tmp, &loaded[0], &loaded).unwrap();
        assert_eq!(res[0].exit_code, 0);
        assert!(res[0].stdout.contains("hello_glcode"));
        assert!(
            !res[0].stdout.contains("glpat-secret123456789"),
            "secret must be masked!"
        );

        assert!(delete_run_config(&tmp, "echo-env").unwrap());
        assert!(load_run_configs(&tmp).is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn builds_rich_jetbrains_style_templates_and_auto_discovers() {
        assert!(builtin_run_templates().len() >= 20);

        let mut cargo_rel = RunConfiguration::from_template("cargo-build", "Release Linux");
        cargo_rel.options.insert("profile".into(), "release".into());
        cargo_rel
            .options
            .insert("features".into(), "gui,simd".into());
        cargo_rel
            .options
            .insert("package".into(), "glcode-cli".into());
        cargo_rel.sync_command_from_options();
        assert_eq!(cargo_rel.program, "cargo");
        assert!(cargo_rel.args.contains(&"--release".to_string()));
        assert!(cargo_rel.args.contains(&"--features".to_string()));
        assert!(cargo_rel.args.contains(&"gui,simd".to_string()));
        assert!(cargo_rel.is_build_target);

        let mut go_cross = RunConfiguration::from_template("go-build", "Linux ARM64");
        go_cross
            .options
            .insert("go_run_after_build".into(), "false".into());
        go_cross.options.insert("goos".into(), "linux".into());
        go_cross.options.insert("goarch".into(), "arm64".into());
        go_cross.options.insert("go_race".into(), "true".into());
        go_cross
            .options
            .insert("go_output".into(), "bin/server".into());
        go_cross
            .options
            .insert("go_target".into(), "./cmd/server".into());
        go_cross.sync_command_from_options();
        let inv = go_cross.resolved_invocation(Path::new("/tmp"));
        assert_eq!(inv.env.get("GOOS").map(String::as_str), Some("linux"));
        assert_eq!(inv.env.get("GOARCH").map(String::as_str), Some("arm64"));
        assert!(inv
            .display_command
            .contains("GOOS=linux GOARCH=arm64 go build -race -o bin/server ./cmd/server"));

        // GoLand-style 2-step Go Build (Run after build + Package path + Working dir + Run with sudo)
        let go_proj = std::env::temp_dir().join(format!("glcode-go-mod-{}", std::process::id()));
        let _ = fs::remove_dir_all(&go_proj);
        fs::create_dir_all(go_proj.join("cmd/app")).unwrap();
        fs::write(
            go_proj.join("go.mod"),
            "module gitlab.example.test/team/go-template\n\ngo 1.22\n",
        )
        .unwrap();
        fs::write(
            go_proj.join("cmd/app/main.go"),
            "package main\nfunc main() {}\n",
        )
        .unwrap();

        let (mod_path, mains) = discover_go_main_packages(&go_proj);
        assert_eq!(
            mod_path.as_deref(),
            Some("gitlab.example.test/team/go-template")
        );
        assert_eq!(
            mains,
            vec![(
                "cmd/app".to_string(),
                "gitlab.example.test/team/go-template/cmd/app".to_string()
            )]
        );

        let mut go_app = RunConfiguration::from_template("go-build", "Start");
        go_app.options.insert("go_kind".into(), "package".into());
        go_app.options.insert(
            "go_target".into(),
            "gitlab.example.test/team/go-template/cmd/app".into(),
        );
        go_app.options.insert(
            "program_args".into(),
            "--config configs/config.yml --debug".into(),
        );
        go_app.run_with_sudo = true;
        go_app.working_dir = ".".into();
        go_app.sync_command_from_options();
        assert!(go_app.go_runs_after_build());
        let steps = go_app.resolve_steps(&go_proj);
        assert_eq!(steps.len(), 2);
        // Step 1: `go build` runs as normal user (NEVER sudo) from module root
        assert_eq!(steps[0].program, "go");
        assert!(!steps[0].needs_sudo);
        assert_eq!(steps[0].working_dir, go_proj);
        assert!(steps[0]
            .args
            .contains(&"gitlab.example.test/team/go-template/cmd/app".to_string()));
        // Step 2: runs compiled binary with sudo and exact program args in working_dir
        assert!(steps[1].needs_sudo);
        assert_eq!(steps[1].working_dir, go_proj);
        assert_eq!(
            steps[1].args,
            vec!["--config", "configs/config.yml", "--debug"]
        );
        assert!(steps[1].terminal_command().contains("sudo -E"));
        assert!(go_app.command_preview().contains("&& sudo "));

        // Directory kind normalizes bare relative `cmd/app` -> `./cmd/app`
        let mut go_dir = RunConfiguration::from_template("go-build", "Dir Build");
        go_dir.options.insert("go_kind".into(), "directory".into());
        go_dir.options.insert("go_target".into(), "cmd/app".into());
        go_dir.sync_command_from_options();
        assert!(go_dir.args.contains(&"./cmd/app".to_string()));
        let _ = fs::remove_dir_all(&go_proj);

        let mut docker = RunConfiguration::from_template("docker-build", "API Image");
        docker
            .options
            .insert("docker_tag".into(), "myapi:v1".into());
        docker.sync_command_from_options();
        assert_eq!(docker.program, "docker");
        assert!(docker.args.contains(&"myapi:v1".to_string()));

        // Compound + before_launch cycle protection
        let mut comp = RunConfiguration::from_template("compound", "All");
        comp.id = "comp-all".into();
        comp.compound_members = vec![cargo_rel.id.clone(), go_cross.id.clone(), "comp-all".into()];
        let all = vec![cargo_rel.clone(), go_cross.clone(), comp.clone()];
        let plan = flatten_execution_plan(&comp, &all);
        assert_eq!(plan.len(), 2);

        let parsed = parse_env_entries("A=1;B=two\nC=3\n#comment");
        assert_eq!(parsed.get("A").map(String::as_str), Some("1"));
        assert_eq!(parsed.get("B").map(String::as_str), Some("two"));
        assert_eq!(parsed.get("C").map(String::as_str), Some("3"));

        // Values containing `;` survive the dialog's format -> parse round trip.
        let mut env = BTreeMap::new();
        env.insert("JAVA_OPTS".to_string(), "-Da=1;-Db=2".to_string());
        env.insert("PATHS".to_string(), "/a;/b".to_string());
        assert_eq!(parse_env_entries(&format_env_entries(&env)), env);
    }
}
