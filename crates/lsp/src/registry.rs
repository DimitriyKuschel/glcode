//! Multi-language LSP 3.17+ server registry, priority routing, and checksum metadata.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LspServerSpec {
    pub id: String,
    pub display_name: String,
    pub binary: String,
    pub args: Vec<String>,
    pub languages: Vec<String>,
    /// Higher priority wins when merging completion/hover/definition across multiple servers on one file.
    pub priority: u8,
    pub license: String,
    pub sha256_checksum: Option<String>,
}

/// Returns all built-in LSP server specifications.
pub fn builtin_lsp_servers(php_server_choice: &str) -> Vec<LspServerSpec> {
    let mut servers = vec![
        LspServerSpec {
            id: "gopls".into(),
            display_name: "gopls (Go)".into(),
            binary: "gopls".into(),
            args: vec!["serve".into()],
            languages: vec!["go".into()],
            priority: 100,
            license: "BSD-3-Clause".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "rust-analyzer".into(),
            display_name: "rust-analyzer (Rust)".into(),
            binary: "rust-analyzer".into(),
            args: vec![],
            languages: vec!["rust".into()],
            priority: 100,
            license: "Apache-2.0 OR MIT".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "typescript-language-server".into(),
            display_name: "TypeScript / JavaScript LSP".into(),
            binary: "typescript-language-server".into(),
            args: vec!["--stdio".into()],
            languages: vec![
                "typescript".into(),
                "javascript".into(),
                "typescriptreact".into(),
                "javascriptreact".into(),
            ],
            priority: 100,
            license: "Apache-2.0".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "basedpyright".into(),
            display_name: "basedpyright (Python)".into(),
            binary: "basedpyright-langserver".into(),
            args: vec!["--stdio".into()],
            languages: vec!["python".into()],
            priority: 100,
            license: "MIT".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "ruff".into(),
            display_name: "Ruff LSP (Python lint/format)".into(),
            binary: "ruff".into(),
            args: vec!["server".into()],
            languages: vec!["python".into()],
            priority: 80,
            license: "MIT".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "vscode-html".into(),
            display_name: "HTML Language Server".into(),
            binary: "vscode-html-language-server".into(),
            args: vec!["--stdio".into()],
            languages: vec!["html".into(), "vue".into(), "svelte".into()],
            priority: 90,
            license: "MIT".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "vscode-css".into(),
            display_name: "CSS / SCSS / Less Language Server".into(),
            binary: "vscode-css-language-server".into(),
            args: vec!["--stdio".into()],
            languages: vec!["css".into(), "scss".into(), "less".into()],
            priority: 90,
            license: "MIT".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "tailwindcss".into(),
            display_name: "Tailwind CSS Language Server".into(),
            binary: "tailwindcss-language-server".into(),
            args: vec!["--stdio".into()],
            languages: vec![
                "html".into(),
                "css".into(),
                "typescriptreact".into(),
                "javascriptreact".into(),
                "vue".into(),
                "svelte".into(),
            ],
            priority: 70,
            license: "MIT".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "jdtls".into(),
            display_name: "Eclipse JDT LS (Java)".into(),
            binary: "jdtls".into(),
            args: vec![],
            languages: vec!["java".into()],
            priority: 100,
            license: "EPL-2.0".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "yaml-language-server".into(),
            display_name: "YAML Language Server".into(),
            binary: "yaml-language-server".into(),
            args: vec!["--stdio".into()],
            languages: vec!["yaml".into()],
            priority: 90,
            license: "MIT".into(),
            sha256_checksum: None,
        },
        LspServerSpec {
            id: "taplo".into(),
            display_name: "Taplo (TOML)".into(),
            binary: "taplo".into(),
            args: vec!["lsp".into(), "stdio".into()],
            languages: vec!["toml".into()],
            priority: 90,
            license: "MIT".into(),
            sha256_checksum: None,
        },
    ];

    // phpactor (MIT) is the default, Intelephense selectable in settings.
    if php_server_choice.eq_ignore_ascii_case("intelephense") {
        servers.push(LspServerSpec {
            id: "intelephense".into(),
            display_name: "Intelephense (PHP)".into(),
            binary: "intelephense".into(),
            args: vec!["--stdio".into()],
            languages: vec!["php".into()],
            priority: 100,
            license: "Proprietary/Freemium (user-selected)".into(),
            sha256_checksum: None,
        });
    } else {
        servers.push(LspServerSpec {
            id: "phpactor".into(),
            display_name: "Phpactor (PHP, default MIT)".into(),
            binary: "phpactor".into(),
            args: vec!["language-server".into()],
            languages: vec!["php".into()],
            priority: 100,
            license: "MIT".into(),
            sha256_checksum: None,
        });
    }

    servers
}

/// Returns all configured LSP servers for `language_id` ordered by descending priority.
pub fn servers_for_language(language_id: &str, php_choice: &str) -> Vec<LspServerSpec> {
    let mut matched: Vec<LspServerSpec> = builtin_lsp_servers(php_choice)
        .into_iter()
        .filter(|s| {
            s.languages
                .iter()
                .any(|l| l.eq_ignore_ascii_case(language_id))
        })
        .collect();
    matched.sort_by_key(|s| std::cmp::Reverse(s.priority));
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_multiple_servers_per_language_and_honors_a9_php_setting() {
        let py = servers_for_language("python", "phpactor");
        assert_eq!(py.len(), 2);
        assert_eq!(py[0].id, "basedpyright");
        assert_eq!(py[1].id, "ruff");

        let php_default = servers_for_language("php", "phpactor");
        assert_eq!(php_default[0].id, "phpactor");

        let php_alt = servers_for_language("php", "intelephense");
        assert_eq!(php_alt[0].id, "intelephense");
    }
}
