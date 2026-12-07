//! Helm release management (`helm list`, `get values`, `upgrade`, `rollback`)
//! and Kustomize manifest preview (`kubectl kustomize` / `kustomize build`)
//!.

use crate::error::{K8sError, K8sResult};
use crate::kubeconfig::{leading_spaces, split_yaml_kv, strip_yaml_comment, unquote};
use crate::resources::{K8sResourceItem, K8sResourceKind, ResourceTree};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

/// Installed Helm release entry parsed from `helm list -o json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelmRelease {
    pub name: String,
    pub namespace: String,
    pub revision: u32,
    pub updated: String,
    pub status: String,
    pub chart: String,
    pub app_version: String,
}

/// Serializable `helm` or `kustomize` command specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelmCommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl HelmCommandSpec {
    pub fn execute(&self) -> K8sResult<String> {
        let output = Command::new(&self.program).args(&self.args).output()?;
        if !output.status.success() {
            return Err(K8sError::CommandFailed {
                program: self.program.clone(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Helm CLI client supporting release listing, values inspection, upgrades,
/// and rollbacks.
#[derive(Debug, Clone)]
pub struct HelmClient {
    pub helm_bin: String,
    pub kubeconfig_path: Option<PathBuf>,
    pub context: Option<String>,
    pub namespace: Option<String>,
}

impl Default for HelmClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HelmClient {
    pub fn new() -> Self {
        Self {
            helm_bin: "helm".to_string(),
            kubeconfig_path: None,
            context: None,
            namespace: None,
        }
    }

    pub fn with_context(context: impl Into<String>, namespace: Option<impl Into<String>>) -> Self {
        Self {
            helm_bin: "helm".to_string(),
            kubeconfig_path: None,
            context: Some(context.into()),
            namespace: namespace.map(Into::into),
        }
    }

    fn base_args(&self, include_namespace: bool) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(path) = &self.kubeconfig_path {
            args.push("--kubeconfig".to_string());
            args.push(path.to_string_lossy().into_owned());
        }
        if let Some(ctx) = &self.context {
            args.push("--kube-context".to_string());
            args.push(ctx.clone());
        }
        if include_namespace {
            if let Some(ns) = &self.namespace {
                args.push("--namespace".to_string());
                args.push(ns.clone());
            }
        }
        args
    }

    /// Parses JSON output produced by `helm list -o json`.
    pub fn parse_releases_json(json: &str) -> K8sResult<Vec<HelmRelease>> {
        let val: Value = serde_json::from_str(json)?;
        let Some(arr) = val.as_array() else {
            return Ok(Vec::new());
        };

        let mut releases = Vec::with_capacity(arr.len());
        for item in arr {
            let revision = match item.get("revision") {
                Some(Value::Number(n)) => n.as_u64().unwrap_or(0) as u32,
                Some(Value::String(s)) => s.trim().parse::<u32>().unwrap_or(0),
                _ => 0,
            };
            releases.push(HelmRelease {
                name: item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                namespace: item
                    .get("namespace")
                    .and_then(Value::as_str)
                    .unwrap_or("default")
                    .to_string(),
                revision,
                updated: item
                    .get("updated")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                status: item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                chart: item
                    .get("chart")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                app_version: item
                    .get("app_version")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }
        Ok(releases)
    }

    pub fn list_releases_command(&self, all_namespaces: bool) -> HelmCommandSpec {
        let mut args = self.base_args(!all_namespaces);
        args.push("list".to_string());
        if all_namespaces {
            args.push("--all-namespaces".to_string());
        }
        args.push("-o".to_string());
        args.push("json".to_string());
        HelmCommandSpec {
            program: self.helm_bin.clone(),
            args,
        }
    }

    pub fn list_releases(&self, all_namespaces: bool) -> K8sResult<Vec<HelmRelease>> {
        let json = self.list_releases_command(all_namespaces).execute()?;
        Self::parse_releases_json(&json)
    }

    pub fn get_values_command(&self, release: &str, all: bool) -> HelmCommandSpec {
        let mut args = self.base_args(true);
        args.push("get".to_string());
        args.push("values".to_string());
        args.push(release.to_string());
        if all {
            args.push("--all".to_string());
        }
        args.push("-o".to_string());
        args.push("yaml".to_string());
        HelmCommandSpec {
            program: self.helm_bin.clone(),
            args,
        }
    }

    pub fn get_values(&self, release: &str, all: bool) -> K8sResult<String> {
        self.get_values_command(release, all).execute()
    }

    pub fn upgrade_command(
        &self,
        release: &str,
        chart: &str,
        values_files: &[&str],
        set_values: &[(String, String)],
        install: bool,
    ) -> HelmCommandSpec {
        let mut args = self.base_args(true);
        args.push("upgrade".to_string());
        if install {
            args.push("--install".to_string());
        }
        args.push(release.to_string());
        args.push(chart.to_string());
        for f in values_files {
            args.push("-f".to_string());
            args.push((*f).to_string());
        }
        for (k, v) in set_values {
            args.push("--set".to_string());
            args.push(format!("{k}={v}"));
        }
        HelmCommandSpec {
            program: self.helm_bin.clone(),
            args,
        }
    }

    pub fn rollback_command(&self, release: &str, revision: u32) -> HelmCommandSpec {
        let mut args = self.base_args(true);
        args.push("rollback".to_string());
        args.push(release.to_string());
        args.push(revision.to_string());
        HelmCommandSpec {
            program: self.helm_bin.clone(),
            args,
        }
    }
}

/// Single Kubernetes resource document split out of rendered multi-doc YAML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenderedManifest {
    pub api_version: Option<String>,
    pub kind: K8sResourceKind,
    pub raw_kind: String,
    pub name: Option<String>,
    pub namespace: Option<String>,
    pub raw_yaml: String,
}

/// Kustomize build / preview model containing both full rendered YAML and the
/// parsed per-resource manifest list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KustomizePreview {
    pub kustomize_dir: String,
    pub rendered_yaml: String,
    pub manifests: Vec<RenderedManifest>,
}

impl KustomizePreview {
    /// Builds either `kubectl kustomize <dir>` or standalone `kustomize build <dir>`.
    pub fn render_command(dir: &str, use_kubectl: bool) -> HelmCommandSpec {
        if use_kubectl {
            HelmCommandSpec {
                program: "kubectl".to_string(),
                args: vec!["kustomize".to_string(), dir.to_string()],
            }
        } else {
            HelmCommandSpec {
                program: "kustomize".to_string(),
                args: vec!["build".to_string(), dir.to_string()],
            }
        }
    }

    /// Executes Kustomize rendering and parses the resulting multi-document YAML.
    pub fn render(dir: &str, use_kubectl: bool) -> K8sResult<Self> {
        let yaml = Self::render_command(dir, use_kubectl).execute()?;
        Ok(Self::parse_rendered_yaml(dir, &yaml))
    }

    /// Splits rendered multi-document YAML (`---` separated) into individual
    /// [`RenderedManifest`] items with extracted `apiVersion`, `kind`,
    /// `metadata.name`, and `metadata.namespace`.
    pub fn parse_rendered_yaml(kustomize_dir: impl Into<String>, rendered_yaml: &str) -> Self {
        let docs = split_yaml_documents(rendered_yaml);
        let manifests = docs.into_iter().map(parse_rendered_doc).collect();
        Self {
            kustomize_dir: kustomize_dir.into(),
            rendered_yaml: rendered_yaml.to_string(),
            manifests,
        }
    }

    /// Projects rendered manifests into a [`ResourceTree`] for IDE preview.
    pub fn to_resource_tree(&self) -> ResourceTree {
        let items = self
            .manifests
            .iter()
            .map(|m| K8sResourceItem {
                kind: m.kind.clone(),
                name: m.name.clone().unwrap_or_else(|| "<unnamed>".to_string()),
                namespace: m.namespace.clone().unwrap_or_else(|| "default".to_string()),
                uid: None,
                status: "Preview".to_string(),
                ready: None,
                restarts: 0,
                created_at: None,
                labels: BTreeMap::new(),
                containers: Vec::new(),
            })
            .collect();
        ResourceTree::from_items(items)
    }
}

/// Splits multi-document YAML cleanly on top-level `---` / `...` boundaries,
/// discarding empty or comment-only documents.
pub fn split_yaml_documents(yaml: &str) -> Vec<String> {
    let mut docs = Vec::new();
    let mut current = Vec::new();

    for line in yaml.lines() {
        let trimmed = line.trim();
        if (trimmed == "---" || trimmed == "...") && leading_spaces(line) == 0 {
            if let Some(doc) = finalize_doc(&current) {
                docs.push(doc);
            }
            current.clear();
        } else {
            current.push(line);
        }
    }

    if let Some(doc) = finalize_doc(&current) {
        docs.push(doc);
    }

    docs
}

fn finalize_doc(lines: &[&str]) -> Option<String> {
    let has_content = lines.iter().any(|l| {
        let t = strip_yaml_comment(l).trim();
        !t.is_empty()
    });
    if !has_content {
        return None;
    }
    Some(lines.join("\n").trim().to_string())
}

fn parse_rendered_doc(raw_yaml: String) -> RenderedManifest {
    let mut api_version = None;
    let mut raw_kind = String::new();
    let mut name = None;
    let mut namespace = None;
    let mut in_metadata = false;
    let mut metadata_child_indent: Option<usize> = None;

    for line in raw_yaml.lines() {
        let stripped = strip_yaml_comment(line);
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = leading_spaces(line);

        if indent == 0 {
            in_metadata = false;
            metadata_child_indent = None;
            if let Some((k, v)) = split_yaml_kv(trimmed) {
                match k {
                    "apiVersion" => api_version = Some(unquote(v)),
                    "kind" => raw_kind = unquote(v),
                    "metadata" => {
                        in_metadata = true;
                    }
                    _ => {}
                }
            }
            continue;
        }

        if in_metadata {
            if metadata_child_indent.is_none() {
                metadata_child_indent = Some(indent);
            }
            // Only pick direct keys inside `metadata:` (avoid nested labels/annotations).
            if Some(indent) == metadata_child_indent {
                if let Some((k, v)) = split_yaml_kv(trimmed) {
                    if k == "name" && name.is_none() && !v.is_empty() {
                        name = Some(unquote(v));
                    } else if k == "namespace" && namespace.is_none() && !v.is_empty() {
                        namespace = Some(unquote(v));
                    }
                }
            }
        }
    }

    let kind = if raw_kind.is_empty() {
        K8sResourceKind::CustomResource("Unknown".to_string())
    } else {
        K8sResourceKind::from_kind_str(&raw_kind)
    };

    RenderedManifest {
        api_version,
        kind,
        raw_kind,
        name,
        namespace,
        raw_yaml,
    }
}
