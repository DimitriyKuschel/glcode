//! GitLab Code Review (MRs, discussions, 1-click suggestion apply) & GitLab CI/CD
//! (pipelines, `.gitlab-ci.yml` parser/linter, `include`/`extends`, SFTP/rsync deployment).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitLabConnection {
    pub base_url: String, // e.g. "https://gitlab.com" or self-hosted URL
    pub project_id: String,
    pub auth_mode: GitLabAuthMode,
    /// Reference to the token (`env:VAR`); tokens themselves live only in the user-private
    /// `integrations.json` (mode `0600`).
    pub secret_key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitLabAuthMode {
    PersonalAccessToken,
    OAuth,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeRequest {
    pub iid: u64,
    pub title: String,
    pub description: String,
    pub author: String,
    pub source_branch: String,
    pub target_branch: String,
    pub state: String,
    pub draft: bool,
    pub pipeline_status: Option<String>,
    pub discussions: Vec<MrDiscussion>,
    pub reviewed_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MrDiscussion {
    pub id: String,
    pub rel_path: Option<String>,
    pub line: Option<u32>,
    pub resolved: bool,
    pub notes: Vec<MrNote>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MrNote {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub created_at: String,
}

/// Parsed GitLab inline ```suggestion:-0+0``` block for 1-click application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestionBlock {
    pub lines_above: usize,
    pub lines_below: usize,
    pub replacement: String,
}

/// Extracts GitLab suggestion blocks from a review comment body.
pub fn parse_gitlab_suggestions(markdown: &str) -> Vec<SuggestionBlock> {
    let mut blocks = Vec::new();
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("```suggestion") {
            let (above, below) = parse_suggestion_range(rest.trim_start_matches(':'));
            let mut body = Vec::new();
            for inner in lines.by_ref() {
                if inner.trim() == "```" {
                    break;
                }
                body.push(inner);
            }
            blocks.push(SuggestionBlock {
                lines_above: above,
                lines_below: below,
                replacement: body.join("\n"),
            });
        }
    }
    blocks
}

fn parse_suggestion_range(spec: &str) -> (usize, usize) {
    let mut above = 0usize;
    let mut below = 0usize;
    if let Some(minus_pos) = spec.find('-') {
        let after = &spec[minus_pos + 1..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        above = digits.parse().unwrap_or(0);
    }
    if let Some(plus_pos) = spec.find('+') {
        let after = &spec[plus_pos + 1..];
        let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
        below = digits.parse().unwrap_or(0);
    }
    (above, below)
}

/// Applies a GitLab `SuggestionBlock` anchored at 1-based `anchor_line` to source text.
pub fn apply_suggestion_to_source(
    source: &str,
    anchor_line_1based: u32,
    suggestion: &SuggestionBlock,
) -> Result<String, String> {
    let lines: Vec<&str> = source.lines().collect();
    if anchor_line_1based == 0 || anchor_line_1based as usize > lines.len() {
        return Err("anchor line out of range".into());
    }
    let idx = anchor_line_1based as usize - 1;
    let start = idx.saturating_sub(suggestion.lines_above);
    let end = (idx + suggestion.lines_below).min(lines.len() - 1);

    let mut out = Vec::new();
    out.extend_from_slice(&lines[..start]);
    for rep in suggestion.replacement.lines() {
        out.push(rep);
    }
    if end + 1 < lines.len() {
        out.extend_from_slice(&lines[end + 1..]);
    }
    let mut joined = out.join("\n");
    if source.ends_with('\n') {
        joined.push('\n');
    }
    Ok(joined)
}

/// Parsed `.gitlab-ci.yml` structure for navigation (`include`/`extends`) and CI linting.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct GitLabCiConfig {
    pub stages: Vec<String>,
    pub includes: Vec<String>,
    pub jobs: BTreeMap<String, GitLabCiJob>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct GitLabCiJob {
    pub name: String,
    pub stage: Option<String>,
    pub extends: Vec<String>,
    pub script: Vec<String>,
    pub is_template: bool,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiLintIssue {
    pub line: u32,
    pub message: String,
}

pub fn parse_gitlab_ci_yml(content: &str) -> GitLabCiConfig {
    let mut cfg = GitLabCiConfig::default();
    let mut current_top: Option<String> = None;
    let mut current_sub: Option<String> = None;

    for (idx, raw) in content.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();

        if indent == 0 && trimmed.ends_with(':') {
            let key = trimmed.trim_end_matches(':').trim().to_string();
            current_top = Some(key.clone());
            current_sub = None;
            if !matches!(
                key.as_str(),
                "stages" | "include" | "variables" | "default" | "workflow" | "cache"
            ) {
                cfg.jobs.insert(
                    key.clone(),
                    GitLabCiJob {
                        is_template: key.starts_with('.'),
                        name: key,
                        line: line_no,
                        ..Default::default()
                    },
                );
            }
            continue;
        }

        let Some(ref top) = current_top else { continue };
        match top.as_str() {
            "stages" => {
                if let Some(item) = trimmed.strip_prefix('-') {
                    cfg.stages.push(
                        item.trim()
                            .trim_matches(|c| c == '"' || c == '\'')
                            .to_string(),
                    );
                }
            }
            "include" => {
                if let Some(rest) = trimmed
                    .strip_prefix("- local:")
                    .or_else(|| trimmed.strip_prefix("local:"))
                {
                    cfg.includes.push(
                        rest.trim()
                            .trim_matches(|c| c == '"' || c == '\'')
                            .to_string(),
                    );
                } else if let Some(item) = trimmed.strip_prefix('-') {
                    let s = item.trim().trim_matches(|c| c == '"' || c == '\'');
                    if !s.contains(':') {
                        cfg.includes.push(s.to_string());
                    }
                }
            }
            _ => {
                if let Some(job) = cfg.jobs.get_mut(top) {
                    if indent == 2 && trimmed.contains(':') {
                        let (k, v) = trimmed.split_once(':').unwrap();
                        let val = v.trim().trim_matches(|c| c == '"' || c == '\'');
                        current_sub = Some(k.trim().to_string());
                        if k.trim() == "stage" && !val.is_empty() {
                            job.stage = Some(val.to_string());
                        } else if k.trim() == "extends" && !val.is_empty() {
                            job.extends.push(val.to_string());
                        }
                    } else if let Some(item) = trimmed.strip_prefix('-') {
                        let val = item
                            .trim()
                            .trim_matches(|c| c == '"' || c == '\'')
                            .to_string();
                        match current_sub.as_deref() {
                            Some("script") => job.script.push(val),
                            Some("extends") => job.extends.push(val),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    cfg
}

/// Validates a parsed `.gitlab-ci.yml` for missing stages, unknown `extends` targets, and empty scripts.
pub fn lint_gitlab_ci(cfg: &GitLabCiConfig) -> Vec<CiLintIssue> {
    let mut issues = Vec::new();
    let default_stages = ["build", "test", "deploy"];
    for job in cfg.jobs.values() {
        if let Some(ref st) = job.stage {
            let known = if cfg.stages.is_empty() {
                default_stages.contains(&st.as_str())
            } else {
                cfg.stages.iter().any(|s| s == st)
            };
            if !known {
                issues.push(CiLintIssue {
                    line: job.line,
                    message: format!("job `{}` references undeclared stage `{st}`", job.name),
                });
            }
        }
        for ext in &job.extends {
            if !cfg.jobs.contains_key(ext) {
                issues.push(CiLintIssue {
                    line: job.line,
                    message: format!("job `{}` extends unknown template `{ext}`", job.name),
                });
            }
        }
        if !job.is_template && job.script.is_empty() && job.extends.is_empty() {
            issues.push(CiLintIssue {
                line: job.line,
                message: format!(
                    "job `{}` has no `script` and does not extend a template",
                    job.name
                ),
            });
        }
    }
    issues
}

/// Classic SFTP/FTP/rsync deployment configuration with path mappings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentTarget {
    pub name: String,
    pub protocol: DeployProtocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auto_upload_on_save: bool,
    pub path_mappings: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeployProtocol {
    Sftp,
    Ftp,
    Rsync,
}

impl DeploymentTarget {
    pub fn build_rsync_command(&self, local_rel: &str) -> Option<Vec<String>> {
        for (local_prefix, remote_prefix) in &self.path_mappings {
            if let Some(rest) = local_rel.strip_prefix(local_prefix.trim_end_matches('/')) {
                let remote = format!(
                    "{}@{}:{}{}",
                    self.username,
                    self.host,
                    remote_prefix.trim_end_matches('/'),
                    rest
                );
                return Some(vec![
                    "rsync".into(),
                    "-az".into(),
                    "-e".into(),
                    format!("ssh -p {}", self.port),
                    local_rel.to_string(),
                    remote,
                ]);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_applies_gitlab_suggestion_block() {
        let md = "Please simplify:\n```suggestion:-0+1\nlet x = compute_fast();\n```\n";
        let blocks = parse_gitlab_suggestions(md);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].lines_below, 1);

        let src = "fn demo() {\n    let a = slow();\n    let x = a;\n}\n";
        let patched = apply_suggestion_to_source(src, 2, &blocks[0]).unwrap();
        assert_eq!(patched, "fn demo() {\nlet x = compute_fast();\n}\n");
    }

    #[test]
    fn parses_and_lints_gitlab_ci_yml() {
        let yml = r#"
stages:
  - test
  - build

include:
  - local: '.gitlab/ci/rust.yml'

.rust_base:
  script:
    - cargo --version

unit_tests:
  stage: test
  extends: .rust_base

broken_job:
  stage: nonexistent
"#;
        let cfg = parse_gitlab_ci_yml(yml);
        assert_eq!(cfg.stages, vec!["test", "build"]);
        assert_eq!(cfg.includes, vec![".gitlab/ci/rust.yml"]);
        let issues = lint_gitlab_ci(&cfg);
        assert_eq!(issues.len(), 2);
    }
}
