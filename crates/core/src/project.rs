//! Project & monorepo auto-detection, script discovery, SDK detection, and templates.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

/// Detected project ecosystem markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ProjectKind {
    Rust,
    Go,
    NodeTs,
    Php,
    CodeIgniter3,
    CodeIgniter4,
    Swoole,
    Laravel,
    Symfony,
    Python,
    JavaMaven,
    JavaGradle,
    DockerCompose,
    GitLabCi,
}

impl ProjectKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust (Cargo)",
            Self::Go => "Go (Modules)",
            Self::NodeTs => "Node / TypeScript",
            Self::Php => "PHP (Composer)",
            Self::CodeIgniter3 => "CodeIgniter 3",
            Self::CodeIgniter4 => "CodeIgniter 4",
            Self::Swoole => "Swoole / OpenSwoole",
            Self::Laravel => "Laravel",
            Self::Symfony => "Symfony",
            Self::Python => "Python",
            Self::JavaMaven => "Java (Maven)",
            Self::JavaGradle => "Java (Gradle)",
            Self::DockerCompose => "Docker Compose",
            Self::GitLabCi => "GitLab CI",
        }
    }
}

/// Discovered runnable script (npm, Makefile, composer, cargo, go, spark, artisan).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredScript {
    pub id: String,
    pub source: String,
    pub name: String,
    pub command: Vec<String>,
    pub working_dir: String,
}

/// Detected local SDK / language toolchain on the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedSdk {
    pub name: String,
    pub binary: String,
    pub path: Option<String>,
    pub version: Option<String>,
}

/// Summary of a workspace opened in GLCode.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectDetection {
    pub root: PathBuf,
    pub name: String,
    pub kinds: Vec<ProjectKind>,
    pub workspace_roots: Vec<String>,
    pub scripts: Vec<DiscoveredScript>,
}

/// Detects project kinds, monorepo roots, and runnable scripts in `root`.
pub fn detect_project(root: &Path) -> ProjectDetection {
    let name = root
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("workspace")
        .to_string();
    let mut kinds = BTreeSet::new();
    let mut workspace_roots = BTreeSet::new();
    let mut scripts = Vec::new();

    if root.join("Cargo.toml").exists() {
        kinds.insert(ProjectKind::Rust);
        if let Ok(raw) = fs::read_to_string(root.join("Cargo.toml")) {
            if let Ok(val) = toml::from_str::<toml::Value>(&raw) {
                if let Some(members) = val
                    .get("workspace")
                    .and_then(|w| w.get("members"))
                    .and_then(|m| m.as_array())
                {
                    for m in members {
                        if let Some(s) = m.as_str() {
                            workspace_roots.insert(s.to_string());
                        }
                    }
                }
            }
        }
        scripts.push(DiscoveredScript {
            id: "cargo:test".into(),
            source: "Cargo.toml".into(),
            name: "cargo test".into(),
            command: vec!["cargo".into(), "test".into()],
            working_dir: ".".into(),
        });
        scripts.push(DiscoveredScript {
            id: "cargo:build".into(),
            source: "Cargo.toml".into(),
            name: "cargo build".into(),
            command: vec!["cargo".into(), "build".into()],
            working_dir: ".".into(),
        });
    }

    if root.join("go.mod").exists() || root.join("go.work").exists() {
        kinds.insert(ProjectKind::Go);
        scripts.push(DiscoveredScript {
            id: "go:test".into(),
            source: "go.mod".into(),
            name: "go test ./...".into(),
            command: vec!["go".into(), "test".into(), "-json".into(), "./...".into()],
            working_dir: ".".into(),
        });
    }

    if root.join("package.json").exists() {
        kinds.insert(ProjectKind::NodeTs);
        if let Ok(raw) = fs::read_to_string(root.join("package.json")) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(obj) = val.get("scripts").and_then(|s| s.as_object()) {
                    let runner = if root.join("pnpm-lock.yaml").exists() {
                        "pnpm"
                    } else if root.join("yarn.lock").exists() {
                        "yarn"
                    } else if root.join("bun.lockb").exists() {
                        "bun"
                    } else {
                        "npm"
                    };
                    for (sname, _cmd) in obj {
                        scripts.push(DiscoveredScript {
                            id: format!("npm:{sname}"),
                            source: "package.json".into(),
                            name: format!("{runner} run {sname}"),
                            command: vec![runner.into(), "run".into(), sname.clone()],
                            working_dir: ".".into(),
                        });
                    }
                }
                if let Some(ws) = val.get("workspaces").and_then(|w| w.as_array()) {
                    for w in ws {
                        if let Some(s) = w.as_str() {
                            workspace_roots.insert(s.to_string());
                        }
                    }
                }
            }
        }
    }

    if root.join("pnpm-workspace.yaml").exists() {
        if let Ok(raw) = fs::read_to_string(root.join("pnpm-workspace.yaml")) {
            for line in raw.lines() {
                let t = line.trim();
                if let Some(item) = t.strip_prefix('-') {
                    let clean = item.trim().trim_matches(|c| c == '\'' || c == '"');
                    if !clean.is_empty() {
                        workspace_roots.insert(clean.to_string());
                    }
                }
            }
        }
    }

    if root.join("composer.json").exists() {
        kinds.insert(ProjectKind::Php);
        if let Ok(raw) = fs::read_to_string(root.join("composer.json")) {
            if raw.contains("codeigniter4/framework") {
                kinds.insert(ProjectKind::CodeIgniter4);
            }
            if raw.contains("swoole") || raw.contains("openswoole") {
                kinds.insert(ProjectKind::Swoole);
            }
            if raw.contains("laravel/framework") {
                kinds.insert(ProjectKind::Laravel);
            }
            if raw.contains("symfony/") {
                kinds.insert(ProjectKind::Symfony);
            }
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(obj) = val.get("scripts").and_then(|s| s.as_object()) {
                    for (sname, _) in obj {
                        scripts.push(DiscoveredScript {
                            id: format!("composer:{sname}"),
                            source: "composer.json".into(),
                            name: format!("composer {sname}"),
                            command: vec!["composer".into(), sname.clone()],
                            working_dir: ".".into(),
                        });
                    }
                }
            }
        }
    }

    if root.join("application/config/routes.php").exists() && root.join("system").exists() {
        kinds.insert(ProjectKind::Php);
        kinds.insert(ProjectKind::CodeIgniter3);
    }
    if root.join("spark").exists() && root.join("app/Config/Routes.php").exists() {
        kinds.insert(ProjectKind::Php);
        kinds.insert(ProjectKind::CodeIgniter4);
        scripts.push(DiscoveredScript {
            id: "ci4:spark-serve".into(),
            source: "spark".into(),
            name: "php spark serve".into(),
            command: vec!["php".into(), "spark".into(), "serve".into()],
            working_dir: ".".into(),
        });
    }
    if root.join("artisan").exists() {
        kinds.insert(ProjectKind::Laravel);
        scripts.push(DiscoveredScript {
            id: "laravel:serve".into(),
            source: "artisan".into(),
            name: "php artisan serve".into(),
            command: vec!["php".into(), "artisan".into(), "serve".into()],
            working_dir: ".".into(),
        });
    }

    if root.join("pyproject.toml").exists() || root.join("requirements.txt").exists() {
        kinds.insert(ProjectKind::Python);
        scripts.push(DiscoveredScript {
            id: "python:pytest".into(),
            source: "pyproject.toml".into(),
            name: "pytest".into(),
            command: vec!["pytest".into()],
            working_dir: ".".into(),
        });
    }
    if root.join("pom.xml").exists() {
        kinds.insert(ProjectKind::JavaMaven);
        scripts.push(DiscoveredScript {
            id: "maven:test".into(),
            source: "pom.xml".into(),
            name: "mvn test".into(),
            command: vec!["mvn".into(), "test".into()],
            working_dir: ".".into(),
        });
    }
    if root.join("build.gradle").exists() || root.join("build.gradle.kts").exists() {
        kinds.insert(ProjectKind::JavaGradle);
    }
    if root.join("compose.yaml").exists()
        || root.join("compose.yml").exists()
        || root.join("docker-compose.yml").exists()
    {
        kinds.insert(ProjectKind::DockerCompose);
    }
    if root.join(".gitlab-ci.yml").exists() {
        kinds.insert(ProjectKind::GitLabCi);
    }

    // Parse Makefile targets
    if let Ok(mk) = fs::read_to_string(root.join("Makefile")) {
        for line in mk.lines() {
            if !line.starts_with('\t')
                && !line.starts_with(' ')
                && !line.starts_with('#')
                && !line.starts_with('.')
            {
                if let Some((target, _)) = line.split_once(':') {
                    let t = target.trim();
                    if !t.is_empty() && !t.contains(' ') && !t.contains('=') && !t.contains('$') {
                        scripts.push(DiscoveredScript {
                            id: format!("make:{t}"),
                            source: "Makefile".into(),
                            name: format!("make {t}"),
                            command: vec!["make".into(), t.to_string()],
                            working_dir: ".".into(),
                        });
                    }
                }
            }
        }
    }

    ProjectDetection {
        root: root.to_path_buf(),
        name,
        kinds: kinds.into_iter().collect(),
        workspace_roots: workspace_roots.into_iter().collect(),
        scripts,
    }
}

/// Probes installed language SDKs and developer tools in PATH.
pub fn detect_installed_sdks() -> Vec<DetectedSdk> {
    let probes: &[(&str, &str, &[&str])] = &[
        ("Rust", "rustc", &["--version"]),
        ("Cargo", "cargo", &["--version"]),
        ("Go", "go", &["version"]),
        ("Node.js", "node", &["--version"]),
        ("PHP", "php", &["-v"]),
        ("Python", "python3", &["--version"]),
        ("Java", "java", &["-version"]),
        ("Git", "git", &["--version"]),
        ("Docker", "docker", &["--version"]),
        ("kubectl", "kubectl", &["version", "--client"]),
        ("gopls", "gopls", &["version"]),
        ("rust-analyzer", "rust-analyzer", &["--version"]),
        ("Delve", "dlv", &["version"]),
    ];

    probes
        .iter()
        .map(|&(name, bin, args)| {
            let path = which_binary(bin);
            let version = path.as_ref().and_then(|p| {
                Command::new(p).args(args).output().ok().and_then(|o| {
                    let out = String::from_utf8_lossy(&o.stdout);
                    let err = String::from_utf8_lossy(&o.stderr);
                    let line = out.lines().next().or_else(|| err.lines().next())?;
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                })
            });
            DetectedSdk {
                name: name.to_string(),
                binary: bin.to_string(),
                path,
                version,
            }
        })
        .collect()
}

pub fn which_binary(bin: &str) -> Option<String> {
    glcode_common::find_executable(bin, &[]).map(|p| p.display().to_string())
}

/// Built-in official project generator templates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectTemplate {
    pub id: String,
    pub name: String,
    pub ecosystem: String,
    pub generator_cmd: Vec<String>,
}

pub fn builtin_project_templates() -> Vec<ProjectTemplate> {
    vec![
        ProjectTemplate {
            id: "cargo-bin".into(),
            name: "Rust Binary (Cargo)".into(),
            ecosystem: "Rust".into(),
            generator_cmd: vec!["cargo".into(), "new".into(), "{name}".into()],
        },
        ProjectTemplate {
            id: "go-mod".into(),
            name: "Go Module".into(),
            ecosystem: "Go".into(),
            generator_cmd: vec!["go".into(), "mod".into(), "init".into(), "{name}".into()],
        },
        ProjectTemplate {
            id: "vite".into(),
            name: "Vite (React / Vue / Svelte)".into(),
            ecosystem: "JS/TS".into(),
            generator_cmd: vec![
                "npm".into(),
                "create".into(),
                "vite@latest".into(),
                "{name}".into(),
            ],
        },
        ProjectTemplate {
            id: "nest".into(),
            name: "NestJS Application".into(),
            ecosystem: "TS".into(),
            generator_cmd: vec![
                "npx".into(),
                "@nestjs/cli".into(),
                "new".into(),
                "{name}".into(),
            ],
        },
        ProjectTemplate {
            id: "nuxt".into(),
            name: "Nuxt Application".into(),
            ecosystem: "Vue/TS".into(),
            generator_cmd: vec![
                "npx".into(),
                "nuxi@latest".into(),
                "init".into(),
                "{name}".into(),
            ],
        },
        ProjectTemplate {
            id: "ci4".into(),
            name: "CodeIgniter 4 AppStarter".into(),
            ecosystem: "PHP".into(),
            generator_cmd: vec![
                "composer".into(),
                "create-project".into(),
                "codeigniter4/appstarter".into(),
                "{name}".into(),
            ],
        },
        ProjectTemplate {
            id: "laravel".into(),
            name: "Laravel Application".into(),
            ecosystem: "PHP".into(),
            generator_cmd: vec![
                "composer".into(),
                "create-project".into(),
                "laravel/laravel".into(),
                "{name}".into(),
            ],
        },
        ProjectTemplate {
            id: "fastapi".into(),
            name: "Python FastAPI (uv)".into(),
            ecosystem: "Python".into(),
            generator_cmd: vec!["uv".into(), "init".into(), "{name}".into()],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_polyglot_project_and_scripts() {
        let tmp = std::env::temp_dir().join(format!("glcode-proj-det-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(
            tmp.join("package.json"),
            r#"{"name":"demo","scripts":{"dev":"vite","test":"vitest"}}"#,
        )
        .unwrap();
        fs::write(
            tmp.join("Makefile"),
            "build:\n\tcargo build\nlint:\n\tcargo clippy\n",
        )
        .unwrap();
        fs::write(
            tmp.join("composer.json"),
            r#"{"require":{"codeigniter4/framework":"^4.5","swoole/ide-helper":"*"}}"#,
        )
        .unwrap();

        let det = detect_project(&tmp);
        assert!(det.kinds.contains(&ProjectKind::NodeTs));
        assert!(det.kinds.contains(&ProjectKind::CodeIgniter4));
        assert!(det.kinds.contains(&ProjectKind::Swoole));
        assert!(det.scripts.iter().any(|s| s.id == "npm:dev"));
        assert!(det.scripts.iter().any(|s| s.id == "make:lint"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
