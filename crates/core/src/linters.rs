//! Unified Static Analyzers & Linters: SARIF 2.1.0 parser, tool adapters,
//! Problems window aggregator, and baseline filtering.

use std::collections::HashSet;

use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Diagnostic {
    pub rel_path: String,
    pub line: u32,
    pub column: u32,
    pub severity: DiagnosticSeverity,
    pub code: Option<String>,
    pub source: String,
    pub message: String,
    pub quick_fix_hint: Option<String>,
}

/// Built-in static analyzer / linter catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinterSpec {
    pub id: String,
    pub name: String,
    pub languages: Vec<String>,
    pub command: Vec<String>,
    pub supports_sarif: bool,
    pub supports_format_on_save: bool,
}

pub fn builtin_linters() -> Vec<LinterSpec> {
    vec![
        LinterSpec {
            id: "clippy".into(),
            name: "Cargo Clippy".into(),
            languages: vec!["rust".into()],
            command: vec![
                "cargo".into(),
                "clippy".into(),
                "--message-format=json".into(),
            ],
            supports_sarif: false,
            supports_format_on_save: false,
        },
        LinterSpec {
            id: "rustfmt".into(),
            name: "rustfmt".into(),
            languages: vec!["rust".into()],
            command: vec!["rustfmt".into()],
            supports_sarif: false,
            supports_format_on_save: true,
        },
        LinterSpec {
            id: "golangci-lint".into(),
            name: "golangci-lint".into(),
            languages: vec!["go".into()],
            command: vec![
                "golangci-lint".into(),
                "run".into(),
                "--out-format=sarif".into(),
            ],
            supports_sarif: true,
            supports_format_on_save: false,
        },
        LinterSpec {
            id: "eslint".into(),
            name: "ESLint".into(),
            languages: vec!["typescript".into(), "javascript".into()],
            command: vec!["npx".into(), "eslint".into(), "-f".into(), "json".into()],
            supports_sarif: false,
            supports_format_on_save: true,
        },
        LinterSpec {
            id: "biome".into(),
            name: "Biome".into(),
            languages: vec!["typescript".into(), "javascript".into(), "json".into()],
            command: vec![
                "npx".into(),
                "biome".into(),
                "check".into(),
                "--reporter=sarif".into(),
            ],
            supports_sarif: true,
            supports_format_on_save: true,
        },
        LinterSpec {
            id: "prettier".into(),
            name: "Prettier".into(),
            languages: vec![
                "typescript".into(),
                "javascript".into(),
                "css".into(),
                "html".into(),
            ],
            command: vec!["npx".into(), "prettier".into(), "--write".into()],
            supports_sarif: false,
            supports_format_on_save: true,
        },
        LinterSpec {
            id: "ruff".into(),
            name: "Ruff".into(),
            languages: vec!["python".into()],
            command: vec![
                "ruff".into(),
                "check".into(),
                "--output-format=sarif".into(),
            ],
            supports_sarif: true,
            supports_format_on_save: true,
        },
        LinterSpec {
            id: "mypy".into(),
            name: "Mypy".into(),
            languages: vec!["python".into()],
            command: vec!["mypy".into(), "--show-column-numbers".into()],
            supports_sarif: false,
            supports_format_on_save: false,
        },
        LinterSpec {
            id: "phpstan".into(),
            name: "PHPStan".into(),
            languages: vec!["php".into()],
            command: vec![
                "vendor/bin/phpstan".into(),
                "analyse".into(),
                "--error-format=json".into(),
            ],
            supports_sarif: false,
            supports_format_on_save: false,
        },
        LinterSpec {
            id: "psalm".into(),
            name: "Psalm".into(),
            languages: vec!["php".into()],
            command: vec!["vendor/bin/psalm".into(), "--output-format=sarif".into()],
            supports_sarif: true,
            supports_format_on_save: false,
        },
        LinterSpec {
            id: "php-cs-fixer".into(),
            name: "PHP-CS-Fixer".into(),
            languages: vec!["php".into()],
            command: vec!["vendor/bin/php-cs-fixer".into(), "fix".into()],
            supports_sarif: false,
            supports_format_on_save: true,
        },
        LinterSpec {
            id: "phpcs".into(),
            name: "PHP_CodeSniffer".into(),
            languages: vec!["php".into()],
            command: vec!["vendor/bin/phpcs".into(), "--report=json".into()],
            supports_sarif: false,
            supports_format_on_save: false,
        },
        LinterSpec {
            id: "checkstyle".into(),
            name: "Checkstyle".into(),
            languages: vec!["java".into()],
            command: vec!["checkstyle".into(), "-f".into(), "sarif".into()],
            supports_sarif: true,
            supports_format_on_save: false,
        },
        LinterSpec {
            id: "semgrep".into(),
            name: "Semgrep".into(),
            languages: vec!["*".into()],
            command: vec!["semgrep".into(), "--sarif".into()],
            supports_sarif: true,
            supports_format_on_save: false,
        },
        LinterSpec {
            id: "trivy".into(),
            name: "Trivy Security".into(),
            languages: vec!["*".into()],
            command: vec![
                "trivy".into(),
                "fs".into(),
                "--format".into(),
                "sarif".into(),
                ".".into(),
            ],
            supports_sarif: true,
            supports_format_on_save: false,
        },
    ]
}

/// Parses standard SARIF 2.1.0 JSON output into unified GLCode `Diagnostic` items.
pub fn parse_sarif(raw_json: &str) -> Result<Vec<Diagnostic>, String> {
    let val: serde_json::Value =
        serde_json::from_str(raw_json).map_err(|e| format!("invalid SARIF JSON: {e}"))?;
    let mut out = Vec::new();

    let Some(runs) = val.get("runs").and_then(|v| v.as_array()) else {
        return Ok(out);
    };

    for run in runs {
        let tool_name = run
            .pointer("/tool/driver/name")
            .and_then(|v| v.as_str())
            .unwrap_or("sarif")
            .to_string();
        let Some(results) = run.get("results").and_then(|v| v.as_array()) else {
            continue;
        };

        for res in results {
            let level = res
                .get("level")
                .and_then(|v| v.as_str())
                .unwrap_or("warning");
            let severity = match level {
                "error" => DiagnosticSeverity::Error,
                "note" => DiagnosticSeverity::Info,
                "none" => DiagnosticSeverity::Hint,
                _ => DiagnosticSeverity::Warning,
            };
            let code = res.get("ruleId").and_then(|v| v.as_str()).map(String::from);
            let message = res
                .pointer("/message/text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let loc = res.pointer("/locations/0/physicalLocation");
            let rel_path = loc
                .and_then(|l| l.pointer("/artifactLocation/uri"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim_start_matches("file://")
                .to_string();
            let line = loc
                .and_then(|l| l.pointer("/region/startLine"))
                .and_then(|v| v.as_u64())
                .unwrap_or(1) as u32;
            let column = loc
                .and_then(|l| l.pointer("/region/startColumn"))
                .and_then(|v| v.as_u64())
                .unwrap_or(1) as u32;

            out.push(Diagnostic {
                rel_path,
                line,
                column,
                severity,
                code,
                source: tool_name.clone(),
                message,
                quick_fix_hint: None,
            });
        }
    }

    Ok(out)
}

/// Parses standard `file:line:col: severity: message` compiler/linter output (mypy, golangci-lint, gcc).
pub fn parse_line_diagnostics(source: &str, output: &str) -> Vec<Diagnostic> {
    let re = Regex::new(r"^([^:\s][^:]*):(\d+):(?:(\d+):)?\s*(error|warning|note|info)?:?\s*(.+)$")
        .unwrap();
    let mut out = Vec::new();
    for line in output.lines() {
        if let Some(cap) = re.captures(line.trim()) {
            let sev = match cap
                .get(4)
                .map(|m| m.as_str().to_ascii_lowercase())
                .as_deref()
            {
                Some("error") => DiagnosticSeverity::Error,
                Some("note") | Some("info") => DiagnosticSeverity::Info,
                _ => DiagnosticSeverity::Warning,
            };
            out.push(Diagnostic {
                rel_path: cap[1].to_string(),
                line: cap[2].parse().unwrap_or(1),
                column: cap
                    .get(3)
                    .and_then(|m| m.as_str().parse().ok())
                    .unwrap_or(1),
                severity: sev,
                code: None,
                source: source.to_string(),
                message: cap[5].trim().to_string(),
                quick_fix_hint: None,
            });
        }
    }
    out
}

/// Baseline snapshot that suppresses pre-existing legacy warnings while reporting new ones.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DiagnosticBaseline {
    fingerprints: HashSet<String>,
}

impl DiagnosticBaseline {
    pub fn from_diagnostics(items: &[Diagnostic]) -> Self {
        let fingerprints = items.iter().map(Self::fingerprint).collect();
        Self { fingerprints }
    }

    pub fn filter_new(&self, items: &[Diagnostic]) -> Vec<Diagnostic> {
        items
            .iter()
            .filter(|d| !self.fingerprints.contains(&Self::fingerprint(d)))
            .cloned()
            .collect()
    }

    fn fingerprint(d: &Diagnostic) -> String {
        format!(
            "{}|{}|{}|{}",
            d.rel_path,
            d.source,
            d.code.as_deref().unwrap_or(""),
            d.message
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sarif_and_applies_baseline_filter() {
        let sarif = r#"{
            "version": "2.1.0",
            "runs": [{
                "tool": { "driver": { "name": "ruff" } },
                "results": [
                    {
                        "ruleId": "F401",
                        "level": "warning",
                        "message": { "text": "Unused import os" },
                        "locations": [{ "physicalLocation": { "artifactLocation": { "uri": "app/main.py" }, "region": { "startLine": 3, "startColumn": 8 } } }]
                    },
                    {
                        "ruleId": "E999",
                        "level": "error",
                        "message": { "text": "Syntax error" },
                        "locations": [{ "physicalLocation": { "artifactLocation": { "uri": "app/bad.py" }, "region": { "startLine": 10, "startColumn": 1 } } }]
                    }
                ]
            }]
        }"#;
        let diags = parse_sarif(sarif).unwrap();
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].source, "ruff");
        assert_eq!(diags[0].line, 3);
        assert_eq!(diags[1].severity, DiagnosticSeverity::Error);

        let baseline = DiagnosticBaseline::from_diagnostics(&diags[0..1]);
        let new_only = baseline.filter_new(&diags);
        assert_eq!(new_only.len(), 1);
        assert_eq!(new_only[0].code.as_deref(), Some("E999"));
    }
}
