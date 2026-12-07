use std::collections::BTreeMap;

use glcode_plugin_api::{
    current_api_version, Capability, CommandContribution, DapAdapterSpec, DapTransport,
    DeclarativeContributions, FrameworkContribution, GrammarContribution, JsonSchemaContribution,
    LspServerSpec, PanelContribution, PanelLocation, PluginManifest, PluginTier,
    ProjectTemplateContribution,
};
use semver::Version;

/// Built-in plugin ID for GLCode's Markdown WYSIWYG, Live Split & Preview studio.
pub const MARKDOWN_PLUGIN_ID: &str = "glcode.lang.markdown";

/// Return all 9 built-in first-party GLCode plugin manifests proving API completeness
/// across languages, documentation, frameworks, and tools.
pub fn builtin_plugins() -> Vec<PluginManifest> {
    vec![
        lang_go(),
        lang_rust(),
        lang_typescript(),
        lang_python(),
        lang_php(),
        lang_java(),
        lang_markdown(),
        tool_docker(),
        tool_gitlab(),
    ]
}

fn lang_go() -> PluginManifest {
    PluginManifest {
        id: "glcode.lang.go".to_string(),
        name: "Go Language Support".to_string(),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Declarative,
        description: "First-class Go support via gopls, Delve DAP, go test, and pprof.".to_string(),
        author: "Greenline Software LLC".to_string(),
        license: "Apache-2.0 OR MIT".to_string(),
        entry: None,
        capabilities: vec![
            Capability::FsRead,
            Capability::Exec {
                allowed_programs: vec!["gopls".into(), "dlv".into(), "go".into()],
            },
        ],
        contributions: DeclarativeContributions {
            grammars: vec![GrammarContribution {
                language: "go".into(),
                scope_name: "source.go".into(),
                extensions: vec!["go".into()],
                wasm_path: None,
            }],
            lsp_servers: vec![LspServerSpec {
                id: "gopls".into(),
                languages: vec!["go".into()],
                command: "gopls".into(),
                args: vec!["serve".into()],
                root_markers: vec!["go.work".into(), "go.mod".into()],
                settings: BTreeMap::from([("staticcheck".into(), "true".into())]),
            }],
            dap_adapters: vec![DapAdapterSpec {
                id: "delve".into(),
                languages: vec!["go".into()],
                command: "dlv".into(),
                args: vec!["dap".into()],
                transport: DapTransport::Stdio,
            }],
            project_templates: vec![ProjectTemplateContribution {
                id: "go.module".into(),
                name: "Go Module".into(),
                language: "go".into(),
                description: "Initialize a new Go module project".into(),
                command: Some("go mod init".into()),
                path: None,
            }],
            commands: vec![
                CommandContribution {
                    id: "go.test.package".into(),
                    title: "Go: Run Package Tests".into(),
                    category: "Go".into(),
                    shortcut: Some("Ctrl+Shift+T".into()),
                },
                CommandContribution {
                    id: "go.mod.tidy".into(),
                    title: "Go: Run go mod tidy".into(),
                    category: "Go".into(),
                    shortcut: None,
                },
            ],
            ..Default::default()
        },
    }
}

fn lang_rust() -> PluginManifest {
    PluginManifest {
        id: "glcode.lang.rust".to_string(),
        name: "Rust Language Support".to_string(),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Declarative,
        description: "Rust support via rust-analyzer, CodeLLDB/lldb-dap, Cargo, and clippy."
            .to_string(),
        author: "Greenline Software LLC".to_string(),
        license: "Apache-2.0 OR MIT".to_string(),
        entry: None,
        capabilities: vec![
            Capability::FsRead,
            Capability::Exec {
                allowed_programs: vec!["rust-analyzer".into(), "lldb-dap".into(), "cargo".into()],
            },
        ],
        contributions: DeclarativeContributions {
            grammars: vec![GrammarContribution {
                language: "rust".into(),
                scope_name: "source.rust".into(),
                extensions: vec!["rs".into()],
                wasm_path: None,
            }],
            lsp_servers: vec![LspServerSpec {
                id: "rust-analyzer".into(),
                languages: vec!["rust".into()],
                command: "rust-analyzer".into(),
                args: vec![],
                root_markers: vec!["Cargo.toml".into()],
                settings: BTreeMap::from([("check.command".into(), "clippy".into())]),
            }],
            dap_adapters: vec![DapAdapterSpec {
                id: "lldb-dap".into(),
                languages: vec!["rust".into()],
                command: "lldb-dap".into(),
                args: vec![],
                transport: DapTransport::Stdio,
            }],
            project_templates: vec![ProjectTemplateContribution {
                id: "rust.cargo-bin".into(),
                name: "Cargo Binary".into(),
                language: "rust".into(),
                description: "Create a Rust binary crate with cargo".into(),
                command: Some("cargo new".into()),
                path: None,
            }],
            commands: vec![CommandContribution {
                id: "rust.cargo.test".into(),
                title: "Rust: Run Cargo Test".into(),
                category: "Rust".into(),
                shortcut: None,
            }],
            ..Default::default()
        },
    }
}

fn lang_typescript() -> PluginManifest {
    PluginManifest {
        id: "glcode.lang.typescript".to_string(),
        name: "TypeScript & JavaScript Support".to_string(),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Declarative,
        description:
            "TypeScript/JavaScript with tsserver, js-debug, and React/Next/Vue/Angular/Svelte/NestJS."
                .to_string(),
        author: "Greenline Software LLC".to_string(),
        license: "Apache-2.0 OR MIT".to_string(),
        entry: None,
        capabilities: vec![
            Capability::FsRead,
            Capability::Exec {
                allowed_programs: vec![
                    "typescript-language-server".into(),
                    "node".into(),
                    "npm".into(),
                    "pnpm".into(),
                ],
            },
        ],
        contributions: DeclarativeContributions {
            grammars: vec![
                GrammarContribution {
                    language: "typescript".into(),
                    scope_name: "source.ts".into(),
                    extensions: vec!["ts".into(), "tsx".into(), "mts".into()],
                    wasm_path: None,
                },
                GrammarContribution {
                    language: "javascript".into(),
                    scope_name: "source.js".into(),
                    extensions: vec!["js".into(), "jsx".into(), "mjs".into()],
                    wasm_path: None,
                },
            ],
            lsp_servers: vec![LspServerSpec {
                id: "typescript-language-server".into(),
                languages: vec![
                    "typescript".into(),
                    "typescriptreact".into(),
                    "javascript".into(),
                    "javascriptreact".into(),
                ],
                command: "typescript-language-server".into(),
                args: vec!["--stdio".into()],
                root_markers: vec!["tsconfig.json".into(), "package.json".into()],
                settings: BTreeMap::new(),
            }],
            dap_adapters: vec![DapAdapterSpec {
                id: "js-debug".into(),
                languages: vec!["typescript".into(), "javascript".into()],
                command: "js-debug-adapter".into(),
                args: vec![],
                transport: DapTransport::Tcp { default_port: 9229 },
            }],
            frameworks: vec![
                FrameworkContribution {
                    id: "framework.nextjs".into(),
                    name: "React / Next.js".into(),
                    language: "typescript".into(),
                    root_markers: vec!["next.config.js".into(), "next.config.mjs".into()],
                    features: vec!["app-router".into(), "component-auto-import".into()],
                },
                FrameworkContribution {
                    id: "framework.vue-nuxt".into(),
                    name: "Vue / Nuxt".into(),
                    language: "typescript".into(),
                    root_markers: vec!["nuxt.config.ts".into()],
                    features: vec!["volar-sfc".into(), "composables-nav".into()],
                },
                FrameworkContribution {
                    id: "framework.nestjs".into(),
                    name: "NestJS".into(),
                    language: "typescript".into(),
                    root_markers: vec!["nest-cli.json".into()],
                    features: vec!["controllers-endpoints".into(), "di-graph".into()],
                },
            ],
            commands: vec![CommandContribution {
                id: "ts.restart-server".into(),
                title: "TypeScript: Restart Language Server".into(),
                category: "TypeScript".into(),
                shortcut: None,
            }],
            ..Default::default()
        },
    }
}

fn lang_python() -> PluginManifest {
    PluginManifest {
        id: "glcode.lang.python".to_string(),
        name: "Python Language Support".to_string(),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Declarative,
        description:
            "Python support with basedpyright, ruff, debugpy, pytest, Django, and FastAPI."
                .to_string(),
        author: "Greenline Software LLC".to_string(),
        license: "Apache-2.0 OR MIT".to_string(),
        entry: None,
        capabilities: vec![
            Capability::FsRead,
            Capability::Exec {
                allowed_programs: vec![
                    "basedpyright-langserver".into(),
                    "ruff".into(),
                    "python3".into(),
                ],
            },
        ],
        contributions: DeclarativeContributions {
            grammars: vec![GrammarContribution {
                language: "python".into(),
                scope_name: "source.python".into(),
                extensions: vec!["py".into(), "pyi".into()],
                wasm_path: None,
            }],
            lsp_servers: vec![
                LspServerSpec {
                    id: "basedpyright".into(),
                    languages: vec!["python".into()],
                    command: "basedpyright-langserver".into(),
                    args: vec!["--stdio".into()],
                    root_markers: vec!["pyproject.toml".into(), "requirements.txt".into()],
                    settings: BTreeMap::new(),
                },
                LspServerSpec {
                    id: "ruff".into(),
                    languages: vec!["python".into()],
                    command: "ruff".into(),
                    args: vec!["server".into()],
                    root_markers: vec!["pyproject.toml".into(), "ruff.toml".into()],
                    settings: BTreeMap::new(),
                },
            ],
            dap_adapters: vec![DapAdapterSpec {
                id: "debugpy".into(),
                languages: vec!["python".into()],
                command: "python3".into(),
                args: vec!["-m".into(), "debugpy.adapter".into()],
                transport: DapTransport::Stdio,
            }],
            frameworks: vec![
                FrameworkContribution {
                    id: "framework.fastapi".into(),
                    name: "FastAPI".into(),
                    language: "python".into(),
                    root_markers: vec!["pyproject.toml".into()],
                    features: vec!["endpoints-panel".into(), "openapi-preview".into()],
                },
                FrameworkContribution {
                    id: "framework.django".into(),
                    name: "Django".into(),
                    language: "python".into(),
                    root_markers: vec!["manage.py".into()],
                    features: vec!["urls-endpoints".into(), "templates".into()],
                },
            ],
            commands: vec![CommandContribution {
                id: "python.select-interpreter".into(),
                title: "Python: Select Virtual Environment".into(),
                category: "Python".into(),
                shortcut: None,
            }],
            ..Default::default()
        },
    }
}

fn lang_php() -> PluginManifest {
    PluginManifest {
        id: "glcode.lang.php".to_string(),
        name: "PHP Language & Frameworks Support".to_string(),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Declarative,
        description:
            "PHP via phpactor (Intelephense option), Xdebug 3 DAP, CodeIgniter 3/4, and Swoole/OpenSwoole."
                .to_string(),
        author: "Greenline Software LLC".to_string(),
        license: "Apache-2.0 OR MIT".to_string(),
        entry: None,
        capabilities: vec![
            Capability::FsRead,
            Capability::Exec {
                allowed_programs: vec![
                    "phpactor".into(),
                    "php".into(),
                    "composer".into(),
                    "phpunit".into(),
                ],
            },
        ],
        contributions: DeclarativeContributions {
            grammars: vec![GrammarContribution {
                language: "php".into(),
                scope_name: "source.php".into(),
                extensions: vec!["php".into(), "phtml".into()],
                wasm_path: None,
            }],
            lsp_servers: vec![LspServerSpec {
                id: "phpactor".into(),
                languages: vec!["php".into()],
                command: "phpactor".into(),
                args: vec!["language-server".into()],
                root_markers: vec!["composer.json".into(), "application/config/routes.php".into()],
                settings: BTreeMap::from([
                    ("language_server_provider".into(), "phpactor".into()),
                    ("optional_provider".into(), "intelephense".into()),
                ]),
            }],
            dap_adapters: vec![DapAdapterSpec {
                id: "xdebug".into(),
                languages: vec!["php".into()],
                command: "php-debug-adapter".into(),
                args: vec![],
                transport: DapTransport::Tcp { default_port: 9003 },
            }],
            frameworks: vec![
                FrameworkContribution {
                    id: "framework.codeigniter3".into(),
                    name: "CodeIgniter 3".into(),
                    language: "php".into(),
                    root_markers: vec![
                        "application/config/routes.php".into(),
                        "system/core/CodeIgniter.php".into(),
                    ],
                    features: vec![
                        "namespace-free-resolution".into(),
                        "loader-model-library-helper".into(),
                        "routes-to-controller-nav".into(),
                        "view-navigation".into(),
                        "query-builder-completion".into(),
                    ],
                },
                FrameworkContribution {
                    id: "framework.codeigniter4".into(),
                    name: "CodeIgniter 4".into(),
                    language: "php".into(),
                    root_markers: vec!["spark".into(), "app/Config/Routes.php".into()],
                    features: vec![
                        "routes-endpoints-panel".into(),
                        "service-model-helper-type-inference".into(),
                        "spark-commands".into(),
                        "migrations-seeders".into(),
                    ],
                },
                FrameworkContribution {
                    id: "framework.swoole".into(),
                    name: "Swoole / OpenSwoole".into(),
                    language: "php".into(),
                    root_markers: vec!["composer.json".into()],
                    features: vec![
                        "api-stubs".into(),
                        "http-ws-tcp-server-detection".into(),
                        "worker-auto-reload".into(),
                        "coroutine-blocking-call-inspections".into(),
                        "worker-logs-panel".into(),
                    ],
                },
            ],
            commands: vec![
                CommandContribution {
                    id: "php.ci4.spark-serve".into(),
                    title: "CodeIgniter 4: Run php spark serve".into(),
                    category: "PHP".into(),
                    shortcut: None,
                },
                CommandContribution {
                    id: "php.swoole.restart-workers".into(),
                    title: "Swoole: Restart Server Workers".into(),
                    category: "PHP".into(),
                    shortcut: None,
                },
            ],
            panels: vec![PanelContribution {
                id: "php.swoole.workers".into(),
                title: "Swoole Workers".into(),
                location: PanelLocation::Bottom,
            }],
            ..Default::default()
        },
    }
}

fn lang_java() -> PluginManifest {
    PluginManifest {
        id: "glcode.lang.java".to_string(),
        name: "Java Language Support".to_string(),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Declarative,
        description:
            "Java support via Eclipse JDT LS, java-debug (JDWP), Maven, Gradle, and Spring Boot."
                .to_string(),
        author: "Greenline Software LLC".to_string(),
        license: "Apache-2.0 OR MIT".to_string(),
        entry: None,
        capabilities: vec![
            Capability::FsRead,
            Capability::Exec {
                allowed_programs: vec!["jdtls".into(), "mvn".into(), "gradle".into()],
            },
        ],
        contributions: DeclarativeContributions {
            grammars: vec![GrammarContribution {
                language: "java".into(),
                scope_name: "source.java".into(),
                extensions: vec!["java".into()],
                wasm_path: None,
            }],
            lsp_servers: vec![LspServerSpec {
                id: "jdtls".into(),
                languages: vec!["java".into()],
                command: "jdtls".into(),
                args: vec![],
                root_markers: vec![
                    "pom.xml".into(),
                    "build.gradle".into(),
                    "build.gradle.kts".into(),
                ],
                settings: BTreeMap::new(),
            }],
            dap_adapters: vec![DapAdapterSpec {
                id: "java-debug".into(),
                languages: vec!["java".into()],
                command: "java-debug-adapter".into(),
                args: vec![],
                transport: DapTransport::Tcp { default_port: 5005 },
            }],
            frameworks: vec![FrameworkContribution {
                id: "framework.spring-boot".into(),
                name: "Spring Boot".into(),
                language: "java".into(),
                root_markers: vec!["pom.xml".into(), "build.gradle".into()],
                features: vec!["endpoints-panel".into(), "spring-initializr".into()],
            }],
            commands: vec![CommandContribution {
                id: "java.reload-project".into(),
                title: "Java: Reload Maven/Gradle Project".into(),
                category: "Java".into(),
                shortcut: None,
            }],
            ..Default::default()
        },
    }
}

fn tool_docker() -> PluginManifest {
    PluginManifest {
        id: "glcode.tool.docker".to_string(),
        name: "Docker & Compose Integration".to_string(),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Declarative,
        description: "Manage containers, images, volumes, networks, and Docker Compose services."
            .to_string(),
        author: "Greenline Software LLC".to_string(),
        license: "Apache-2.0 OR MIT".to_string(),
        entry: None,
        capabilities: vec![
            Capability::FsRead,
            Capability::Exec {
                allowed_programs: vec!["docker".into(), "podman".into()],
            },
        ],
        contributions: DeclarativeContributions {
            grammars: vec![GrammarContribution {
                language: "dockerfile".into(),
                scope_name: "source.dockerfile".into(),
                extensions: vec!["dockerfile".into()],
                wasm_path: None,
            }],
            commands: vec![
                CommandContribution {
                    id: "docker.compose.up".into(),
                    title: "Docker Compose: Up Services".into(),
                    category: "Docker".into(),
                    shortcut: None,
                },
                CommandContribution {
                    id: "docker.compose.down".into(),
                    title: "Docker Compose: Down Services".into(),
                    category: "Docker".into(),
                    shortcut: None,
                },
            ],
            panels: vec![PanelContribution {
                id: "glcode.docker.panel".into(),
                title: "Docker".into(),
                location: PanelLocation::Bottom,
            }],
            ..Default::default()
        },
    }
}

fn tool_gitlab() -> PluginManifest {
    PluginManifest {
        id: "glcode.tool.gitlab".to_string(),
        name: "GitLab Code Review & CI/CD".to_string(),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Declarative,
        description:
            "GitLab Merge Request review, CI/CD pipelines, .gitlab-ci.yml schema, and environments."
                .to_string(),
        author: "Greenline Software LLC".to_string(),
        license: "Apache-2.0 OR MIT".to_string(),
        entry: None,
        capabilities: vec![
            Capability::FsRead,
            Capability::Network {
                allowed_domains: vec!["gitlab.com".into(), "*.gitlab.com".into()],
            },
            Capability::Secrets,
        ],
        contributions: DeclarativeContributions {
            json_schemas: vec![JsonSchemaContribution {
                file_match: vec![".gitlab-ci.yml".into(), ".gitlab-ci.yaml".into()],
                schema_path: "schemas/gitlab-ci.schema.json".into(),
            }],
            commands: vec![
                CommandContribution {
                    id: "gitlab.mr.list".into(),
                    title: "GitLab: Open Merge Requests".into(),
                    category: "GitLab".into(),
                    shortcut: None,
                },
                CommandContribution {
                    id: "gitlab.ci.lint".into(),
                    title: "GitLab: Validate .gitlab-ci.yml".into(),
                    category: "GitLab".into(),
                    shortcut: None,
                },
            ],
            panels: vec![
                PanelContribution {
                    id: "glcode.gitlab.mr".into(),
                    title: "GitLab Merge Requests".into(),
                    location: PanelLocation::Left,
                },
                PanelContribution {
                    id: "glcode.gitlab.pipelines".into(),
                    title: "GitLab Pipelines".into(),
                    location: PanelLocation::Bottom,
                },
            ],
            ..Default::default()
        },
    }
}

fn lang_markdown() -> PluginManifest {
    PluginManifest {
        id: MARKDOWN_PLUGIN_ID.to_string(),
        name: "Markdown WYSIWYG & Preview".to_string(),
        version: Version::new(0, 1, 0),
        api_version: current_api_version(),
        tier: PluginTier::Declarative,
        description: "First-class Markdown editor with WYSIWYG visual rich-text editing, live side-by-side code + preview split, rendered document view, GFM tables, interactive task checklists, GitHub alerts, and syntax-highlighted code blocks.".to_string(),
        author: "Greenline Software LLC".to_string(),
        license: "Apache-2.0 OR MIT".to_string(),
        entry: None,
        capabilities: vec![Capability::FsRead, Capability::FsWrite],
        contributions: DeclarativeContributions {
            grammars: vec![GrammarContribution {
                language: "markdown".into(),
                scope_name: "text.html.markdown".into(),
                extensions: vec!["md".into(), "markdown".into(), "mdx".into()],
                wasm_path: None,
            }],
            frameworks: vec![FrameworkContribution {
                id: "framework.gfm".into(),
                name: "GitHub Flavored Markdown".into(),
                language: "markdown".into(),
                root_markers: vec!["README.md".into()],
                features: vec![
                    "wysiwyg-editor".into(),
                    "live-split-preview".into(),
                    "rendered-preview".into(),
                    "gfm-tables".into(),
                    "interactive-task-lists".into(),
                    "github-alerts".into(),
                ],
            }],
            commands: vec![
                CommandContribution {
                    id: "glcode.markdown.modeWysiwyg".into(),
                    title: "Markdown: WYSIWYG Visual Editor".into(),
                    category: "Markdown".into(),
                    shortcut: None,
                },
                CommandContribution {
                    id: "glcode.markdown.modeLive".into(),
                    title: "Markdown: Live Split (Code + Preview)".into(),
                    category: "Markdown".into(),
                    shortcut: None,
                },
                CommandContribution {
                    id: "glcode.markdown.modePreview".into(),
                    title: "Markdown: Rendered Preview".into(),
                    category: "Markdown".into(),
                    shortcut: None,
                },
                CommandContribution {
                    id: "glcode.markdown.modeSource".into(),
                    title: "Markdown: Source Code Only".into(),
                    category: "Markdown".into(),
                    shortcut: None,
                },
            ],
            ..Default::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtin_plugins_are_valid_and_unique() {
        let builtins = builtin_plugins();
        assert_eq!(builtins.len(), 9);

        let ids: Vec<&str> = builtins.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "glcode.lang.go",
                "glcode.lang.rust",
                "glcode.lang.typescript",
                "glcode.lang.python",
                "glcode.lang.php",
                "glcode.lang.java",
                "glcode.lang.markdown",
                "glcode.tool.docker",
                "glcode.tool.gitlab",
            ]
        );

        for manifest in &builtins {
            manifest
                .validate()
                .unwrap_or_else(|e| panic!("builtin {} invalid: {e}", manifest.id));
        }

        let php = builtins.iter().find(|m| m.id == "glcode.lang.php").unwrap();
        let fw_ids: Vec<&str> = php
            .contributions
            .frameworks
            .iter()
            .map(|f| f.id.as_str())
            .collect();
        assert!(fw_ids.contains(&"framework.codeigniter3"));
        assert!(fw_ids.contains(&"framework.codeigniter4"));
        assert!(fw_ids.contains(&"framework.swoole"));
    }
}
