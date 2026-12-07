//! Kubernetes resource tree, `kubectl` JSON parser, command builders &
//! executors (logs, exec, port-forward, scale, rollout restart, get/apply YAML),
//! and LCS-based YAML diff engine.

use crate::error::{K8sError, K8sResult};
use crate::kubeconfig::KubeConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Kubernetes resource categories shown in the IDE resource tree.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum K8sResourceKind {
    Deployment,
    Pod,
    Service,
    Ingress,
    ConfigMap,
    Secret,
    Job,
    CronJob,
    CustomResource(String),
}

impl K8sResourceKind {
    pub fn kubectl_type(&self) -> &str {
        match self {
            Self::Deployment => "deployments",
            Self::Pod => "pods",
            Self::Service => "services",
            Self::Ingress => "ingresses",
            Self::ConfigMap => "configmaps",
            Self::Secret => "secrets",
            Self::Job => "jobs",
            Self::CronJob => "cronjobs",
            Self::CustomResource(crd) => crd.as_str(),
        }
    }

    pub fn display_name(&self) -> &str {
        match self {
            Self::Deployment => "Deployments",
            Self::Pod => "Pods",
            Self::Service => "Services",
            Self::Ingress => "Ingresses",
            Self::ConfigMap => "ConfigMaps",
            Self::Secret => "Secrets",
            Self::Job => "Jobs",
            Self::CronJob => "CronJobs",
            Self::CustomResource(crd) => crd.as_str(),
        }
    }

    pub fn from_kind_str(kind: &str) -> Self {
        match kind.trim().to_ascii_lowercase().as_str() {
            "deployment" | "deployments" => Self::Deployment,
            "pod" | "pods" => Self::Pod,
            "service" | "services" | "svc" => Self::Service,
            "ingress" | "ingresses" | "ing" => Self::Ingress,
            "configmap" | "configmaps" | "cm" => Self::ConfigMap,
            "secret" | "secrets" => Self::Secret,
            "job" | "jobs" => Self::Job,
            "cronjob" | "cronjobs" | "cj" => Self::CronJob,
            other => Self::CustomResource(other.to_string()),
        }
    }

    pub fn all_builtin() -> Vec<Self> {
        vec![
            Self::Deployment,
            Self::Pod,
            Self::Service,
            Self::Ingress,
            Self::ConfigMap,
            Self::Secret,
            Self::Job,
            Self::CronJob,
        ]
    }
}

/// Summary of an individual Kubernetes object parsed from `kubectl get -o json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct K8sResourceItem {
    pub kind: K8sResourceKind,
    pub name: String,
    pub namespace: String,
    pub uid: Option<String>,
    pub status: String,
    pub ready: Option<String>,
    pub restarts: u32,
    pub created_at: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub containers: Vec<String>,
}

/// Resources of a single kind inside one namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceKindGroup {
    pub kind: K8sResourceKind,
    pub items: Vec<K8sResourceItem>,
}

/// Namespace subtree inside [`ResourceTree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespaceResources {
    pub namespace: String,
    pub groups: Vec<ResourceKindGroup>,
}

/// Hierarchical Kubernetes resource tree grouped by namespace and resource kind.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceTree {
    pub namespaces: Vec<NamespaceResources>,
}

impl ResourceTree {
    pub fn from_items(items: Vec<K8sResourceItem>) -> Self {
        let mut by_ns: BTreeMap<String, BTreeMap<K8sResourceKind, Vec<K8sResourceItem>>> =
            BTreeMap::new();
        for item in items {
            let ns = if item.namespace.is_empty() {
                "default".to_string()
            } else {
                item.namespace.clone()
            };
            by_ns
                .entry(ns)
                .or_default()
                .entry(item.kind.clone())
                .or_default()
                .push(item);
        }

        let namespaces = by_ns
            .into_iter()
            .map(|(namespace, kinds)| {
                let groups = kinds
                    .into_iter()
                    .map(|(kind, mut items)| {
                        items.sort_by(|a, b| a.name.cmp(&b.name));
                        ResourceKindGroup { kind, items }
                    })
                    .collect();
                NamespaceResources { namespace, groups }
            })
            .collect();

        Self { namespaces }
    }

    pub fn insert(&mut self, item: K8sResourceItem) {
        let ns_name = if item.namespace.is_empty() {
            "default".to_string()
        } else {
            item.namespace.clone()
        };
        let ns_node = match self.namespaces.iter_mut().find(|n| n.namespace == ns_name) {
            Some(node) => node,
            None => {
                self.namespaces.push(NamespaceResources {
                    namespace: ns_name,
                    groups: Vec::new(),
                });
                self.namespaces.last_mut().expect("just pushed")
            }
        };

        if let Some(group) = ns_node.groups.iter_mut().find(|g| g.kind == item.kind) {
            group.items.push(item);
        } else {
            ns_node.groups.push(ResourceKindGroup {
                kind: item.kind.clone(),
                items: vec![item],
            });
        }
    }

    pub fn items_in_namespace(&self, namespace: &str) -> Vec<&K8sResourceItem> {
        self.namespaces
            .iter()
            .find(|n| n.namespace == namespace)
            .map(|n| n.groups.iter().flat_map(|g| g.items.iter()).collect())
            .unwrap_or_default()
    }

    pub fn items_by_kind(&self, namespace: &str, kind: &K8sResourceKind) -> Vec<&K8sResourceItem> {
        self.namespaces
            .iter()
            .find(|n| n.namespace == namespace)
            .and_then(|n| n.groups.iter().find(|g| &g.kind == kind))
            .map(|g| g.items.iter().collect())
            .unwrap_or_default()
    }

    pub fn total_count(&self) -> usize {
        self.namespaces
            .iter()
            .flat_map(|n| n.groups.iter())
            .map(|g| g.items.len())
            .sum()
    }
}

/// Line classification inside [`YamlDiff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum YamlDiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YamlDiffLine {
    pub kind: YamlDiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
}

/// Line-level diff between two Kubernetes YAML manifests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct YamlDiff {
    pub lines: Vec<YamlDiffLine>,
    pub added_count: usize,
    pub removed_count: usize,
    pub unified: String,
}

impl YamlDiff {
    pub fn has_changes(&self) -> bool {
        self.added_count > 0 || self.removed_count > 0
    }
}

/// Computes an LCS line diff between `old_yaml` and `new_yaml`.
pub fn diff_yaml(old_yaml: &str, new_yaml: &str) -> YamlDiff {
    let old_lines: Vec<&str> = old_yaml.lines().collect();
    let new_lines: Vec<&str> = new_yaml.lines().collect();
    let m = old_lines.len();
    let n = new_lines.len();

    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            if old_lines[i] == new_lines[j] {
                dp[i][j] = dp[i + 1][j + 1] + 1;
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut lines = Vec::new();
    let mut unified = String::new();
    let mut added_count = 0usize;
    let mut removed_count = 0usize;
    let (mut i, mut j) = (0usize, 0usize);

    while i < m && j < n {
        if old_lines[i] == new_lines[j] {
            lines.push(YamlDiffLine {
                kind: YamlDiffLineKind::Context,
                old_line: Some(i + 1),
                new_line: Some(j + 1),
                text: old_lines[i].to_string(),
            });
            unified.push(' ');
            unified.push_str(old_lines[i]);
            unified.push('\n');
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            lines.push(YamlDiffLine {
                kind: YamlDiffLineKind::Removed,
                old_line: Some(i + 1),
                new_line: None,
                text: old_lines[i].to_string(),
            });
            unified.push('-');
            unified.push_str(old_lines[i]);
            unified.push('\n');
            removed_count += 1;
            i += 1;
        } else {
            lines.push(YamlDiffLine {
                kind: YamlDiffLineKind::Added,
                old_line: None,
                new_line: Some(j + 1),
                text: new_lines[j].to_string(),
            });
            unified.push('+');
            unified.push_str(new_lines[j]);
            unified.push('\n');
            added_count += 1;
            j += 1;
        }
    }

    while i < m {
        lines.push(YamlDiffLine {
            kind: YamlDiffLineKind::Removed,
            old_line: Some(i + 1),
            new_line: None,
            text: old_lines[i].to_string(),
        });
        unified.push('-');
        unified.push_str(old_lines[i]);
        unified.push('\n');
        removed_count += 1;
        i += 1;
    }

    while j < n {
        lines.push(YamlDiffLine {
            kind: YamlDiffLineKind::Added,
            old_line: None,
            new_line: Some(j + 1),
            text: new_lines[j].to_string(),
        });
        unified.push('+');
        unified.push_str(new_lines[j]);
        unified.push('\n');
        added_count += 1;
        j += 1;
    }

    YamlDiff {
        lines,
        added_count,
        removed_count,
        unified,
    }
}

/// Parses `kubectl get <kind> -o json` output (either a `List` or a single
/// object) into [`K8sResourceItem`] entries.
pub fn parse_kubectl_list_json(json: &str) -> K8sResult<Vec<K8sResourceItem>> {
    let val: Value = serde_json::from_str(json)?;
    let kind_str = val.get("kind").and_then(Value::as_str).unwrap_or("");

    let raw_items: Vec<&Value> = if kind_str == "List" || kind_str.ends_with("List") {
        val.get("items")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    } else if val.is_object() && val.get("metadata").is_some() {
        vec![&val]
    } else {
        Vec::new()
    };

    let mut out = Vec::with_capacity(raw_items.len());
    for obj in raw_items {
        out.push(parse_single_k8s_object(obj));
    }
    Ok(out)
}

fn parse_single_k8s_object(obj: &Value) -> K8sResourceItem {
    let raw_kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("CustomResource");
    let kind = K8sResourceKind::from_kind_str(raw_kind);
    let meta = obj.get("metadata");
    let name = meta
        .and_then(|m| m.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let namespace = meta
        .and_then(|m| m.get("namespace"))
        .and_then(Value::as_str)
        .unwrap_or("default")
        .to_string();
    let uid = meta
        .and_then(|m| m.get("uid"))
        .and_then(Value::as_str)
        .map(String::from);
    let created_at = meta
        .and_then(|m| m.get("creationTimestamp"))
        .and_then(Value::as_str)
        .map(String::from);

    let mut labels = BTreeMap::new();
    if let Some(lmap) = meta
        .and_then(|m| m.get("labels"))
        .and_then(Value::as_object)
    {
        for (k, v) in lmap {
            if let Some(s) = v.as_str() {
                labels.insert(k.clone(), s.to_string());
            }
        }
    }

    let mut containers = Vec::new();
    if let Some(cs) = obj
        .get("spec")
        .and_then(|s| s.get("containers"))
        .and_then(Value::as_array)
    {
        for c in cs {
            if let Some(cname) = c.get("name").and_then(Value::as_str) {
                containers.push(cname.to_string());
            }
        }
    }

    let (status, ready, restarts) = extract_status_summary(&kind, obj);

    K8sResourceItem {
        kind,
        name,
        namespace,
        uid,
        status,
        ready,
        restarts,
        created_at,
        labels,
        containers,
    }
}

fn extract_status_summary(kind: &K8sResourceKind, obj: &Value) -> (String, Option<String>, u32) {
    let status_obj = obj.get("status");
    match kind {
        K8sResourceKind::Pod => {
            let phase = status_obj
                .and_then(|s| s.get("phase"))
                .and_then(Value::as_str)
                .unwrap_or("Unknown")
                .to_string();
            let cstatuses = status_obj
                .and_then(|s| s.get("containerStatuses"))
                .and_then(Value::as_array);
            let mut ready_cnt = 0usize;
            let mut total_cnt = 0usize;
            let mut restarts = 0u32;
            let mut waiting_reason: Option<String> = None;
            if let Some(arr) = cstatuses {
                total_cnt = arr.len();
                for cs in arr {
                    if cs.get("ready").and_then(Value::as_bool).unwrap_or(false) {
                        ready_cnt += 1;
                    }
                    restarts += cs.get("restartCount").and_then(Value::as_u64).unwrap_or(0) as u32;
                    if waiting_reason.is_none() {
                        waiting_reason = cs
                            .get("state")
                            .and_then(|st| st.get("waiting"))
                            .and_then(|w| w.get("reason"))
                            .and_then(Value::as_str)
                            .map(String::from);
                    }
                }
            }
            let effective_status = waiting_reason.unwrap_or(phase);
            let ready = if total_cnt > 0 {
                Some(format!("{ready_cnt}/{total_cnt}"))
            } else {
                None
            };
            (effective_status, ready, restarts)
        }
        K8sResourceKind::Deployment => {
            let desired = obj
                .get("spec")
                .and_then(|s| s.get("replicas"))
                .and_then(Value::as_u64)
                .unwrap_or(1);
            let ready_rep = status_obj
                .and_then(|s| s.get("readyReplicas"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let state = if ready_rep >= desired {
                "Available"
            } else {
                "Progressing"
            };
            (state.to_string(), Some(format!("{ready_rep}/{desired}")), 0)
        }
        K8sResourceKind::Service => {
            let svc_type = obj
                .get("spec")
                .and_then(|s| s.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("ClusterIP");
            let ip = obj
                .get("spec")
                .and_then(|s| s.get("clusterIP"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let summary = if ip.is_empty() {
                svc_type.to_string()
            } else {
                format!("{svc_type} ({ip})")
            };
            (summary, None, 0)
        }
        K8sResourceKind::Ingress => {
            let hosts: Vec<&str> = obj
                .get("spec")
                .and_then(|s| s.get("rules"))
                .and_then(Value::as_array)
                .map(|rules| {
                    rules
                        .iter()
                        .filter_map(|r| r.get("host").and_then(Value::as_str))
                        .collect()
                })
                .unwrap_or_default();
            let summary = if hosts.is_empty() {
                "Active".to_string()
            } else {
                hosts.join(", ")
            };
            (summary, None, 0)
        }
        K8sResourceKind::ConfigMap => {
            let keys = obj
                .get("data")
                .and_then(Value::as_object)
                .map(|m| m.len())
                .unwrap_or(0);
            (format!("{keys} keys"), None, 0)
        }
        K8sResourceKind::Secret => {
            let stype = obj.get("type").and_then(Value::as_str).unwrap_or("Opaque");
            (stype.to_string(), None, 0)
        }
        K8sResourceKind::Job => {
            let succeeded = status_obj
                .and_then(|s| s.get("succeeded"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let failed = status_obj
                .and_then(|s| s.get("failed"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let state = if succeeded > 0 {
                "Complete"
            } else if failed > 0 {
                "Failed"
            } else {
                "Running"
            };
            (state.to_string(), Some(format!("{succeeded}/1")), 0)
        }
        K8sResourceKind::CronJob => {
            let schedule = obj
                .get("spec")
                .and_then(|s| s.get("schedule"))
                .and_then(Value::as_str)
                .unwrap_or("* * * * *");
            (schedule.to_string(), None, 0)
        }
        K8sResourceKind::CustomResource(_) => {
            let phase = status_obj
                .and_then(|s| s.get("phase"))
                .and_then(Value::as_str)
                .unwrap_or("Active");
            (phase.to_string(), None, 0)
        }
    }
}

/// Serializable `kubectl` command specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KubectlCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
}

impl KubectlCommandSpec {
    pub fn execute(&self) -> K8sResult<String> {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        if self.stdin.is_some() {
            cmd.stdin(Stdio::piped());
        }
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let mut child = cmd.spawn()?;
        if let Some(input) = &self.stdin {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(input.as_bytes())?;
            }
        }
        let output = child.wait_with_output()?;
        if !output.status.success() {
            return Err(K8sError::CommandFailed {
                program: self.program.clone(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Kubernetes cluster client backed by `kubectl` command specs & executors.
#[derive(Debug, Clone)]
pub struct K8sClient {
    pub kubectl_bin: String,
    pub kubeconfig_path: Option<PathBuf>,
    pub context: Option<String>,
    pub namespace: Option<String>,
}

impl Default for K8sClient {
    fn default() -> Self {
        Self::new()
    }
}

impl K8sClient {
    pub fn new() -> Self {
        Self {
            kubectl_bin: "kubectl".to_string(),
            kubeconfig_path: None,
            context: None,
            namespace: None,
        }
    }

    pub fn with_context(context: impl Into<String>, namespace: Option<impl Into<String>>) -> Self {
        Self {
            kubectl_bin: "kubectl".to_string(),
            kubeconfig_path: None,
            context: Some(context.into()),
            namespace: namespace.map(Into::into),
        }
    }

    pub fn from_kubeconfig(cfg: &KubeConfig) -> Self {
        Self {
            kubectl_bin: "kubectl".to_string(),
            kubeconfig_path: None,
            context: cfg.current_context.clone(),
            namespace: cfg.current_context().and_then(|c| c.namespace.clone()),
        }
    }

    fn base_args(&self, include_namespace: bool) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(path) = &self.kubeconfig_path {
            args.push("--kubeconfig".to_string());
            args.push(path.to_string_lossy().into_owned());
        }
        if let Some(ctx) = &self.context {
            args.push("--context".to_string());
            args.push(ctx.clone());
        }
        if include_namespace {
            if let Some(ns) = &self.namespace {
                args.push("-n".to_string());
                args.push(ns.clone());
            }
        }
        args
    }

    pub fn list_resources_command(
        &self,
        kind: &K8sResourceKind,
        all_namespaces: bool,
    ) -> KubectlCommandSpec {
        let mut args = self.base_args(!all_namespaces);
        args.push("get".to_string());
        args.push(kind.kubectl_type().to_string());
        if all_namespaces {
            args.push("--all-namespaces".to_string());
        }
        args.push("-o".to_string());
        args.push("json".to_string());
        KubectlCommandSpec {
            program: self.kubectl_bin.clone(),
            args,
            stdin: None,
        }
    }

    pub fn pod_logs_command(
        &self,
        pod: &str,
        container: Option<&str>,
        follow: bool,
        tail: Option<usize>,
        previous: bool,
    ) -> KubectlCommandSpec {
        let mut args = self.base_args(true);
        args.push("logs".to_string());
        args.push(pod.to_string());
        if let Some(c) = container {
            args.push("-c".to_string());
            args.push(c.to_string());
        }
        if follow {
            args.push("-f".to_string());
        }
        if let Some(n) = tail {
            args.push(format!("--tail={n}"));
        }
        if previous {
            args.push("--previous".to_string());
        }
        KubectlCommandSpec {
            program: self.kubectl_bin.clone(),
            args,
            stdin: None,
        }
    }

    pub fn exec_command(
        &self,
        pod: &str,
        container: Option<&str>,
        cmd: &[&str],
        interactive_tty: bool,
    ) -> KubectlCommandSpec {
        let mut args = self.base_args(true);
        args.push("exec".to_string());
        if interactive_tty {
            args.push("-it".to_string());
        }
        args.push(pod.to_string());
        if let Some(c) = container {
            args.push("-c".to_string());
            args.push(c.to_string());
        }
        args.push("--".to_string());
        if cmd.is_empty() {
            args.push("/bin/sh".to_string());
        } else {
            args.extend(cmd.iter().map(|s| (*s).to_string()));
        }
        KubectlCommandSpec {
            program: self.kubectl_bin.clone(),
            args,
            stdin: None,
        }
    }

    pub fn port_forward_command(
        &self,
        target: &str,
        local_port: u16,
        remote_port: u16,
    ) -> KubectlCommandSpec {
        let mut args = self.base_args(true);
        args.push("port-forward".to_string());
        args.push(target.to_string());
        args.push(format!("{local_port}:{remote_port}"));
        KubectlCommandSpec {
            program: self.kubectl_bin.clone(),
            args,
            stdin: None,
        }
    }

    pub fn scale_command(
        &self,
        kind: &K8sResourceKind,
        name: &str,
        replicas: u32,
    ) -> KubectlCommandSpec {
        let mut args = self.base_args(true);
        args.push("scale".to_string());
        args.push(format!("{}/{name}", kind.kubectl_type()));
        args.push(format!("--replicas={replicas}"));
        KubectlCommandSpec {
            program: self.kubectl_bin.clone(),
            args,
            stdin: None,
        }
    }

    pub fn rollout_restart_command(
        &self,
        kind: &K8sResourceKind,
        name: &str,
    ) -> KubectlCommandSpec {
        let mut args = self.base_args(true);
        args.push("rollout".to_string());
        args.push("restart".to_string());
        args.push(format!("{}/{name}", kind.kubectl_type()));
        KubectlCommandSpec {
            program: self.kubectl_bin.clone(),
            args,
            stdin: None,
        }
    }

    pub fn get_yaml_command(&self, kind: &K8sResourceKind, name: &str) -> KubectlCommandSpec {
        let mut args = self.base_args(true);
        args.push("get".to_string());
        args.push(kind.kubectl_type().to_string());
        args.push(name.to_string());
        args.push("-o".to_string());
        args.push("yaml".to_string());
        KubectlCommandSpec {
            program: self.kubectl_bin.clone(),
            args,
            stdin: None,
        }
    }

    pub fn apply_yaml_command(&self, yaml: &str, dry_run: bool) -> KubectlCommandSpec {
        let mut args = self.base_args(true);
        args.push("apply".to_string());
        if dry_run {
            args.push("--dry-run=server".to_string());
        }
        args.push("-f".to_string());
        args.push("-".to_string());
        KubectlCommandSpec {
            program: self.kubectl_bin.clone(),
            args,
            stdin: Some(yaml.to_string()),
        }
    }

    // Live executors backed by the command builders.
    pub fn list_resources(
        &self,
        kind: &K8sResourceKind,
        all_namespaces: bool,
    ) -> K8sResult<ResourceTree> {
        let json = self
            .list_resources_command(kind, all_namespaces)
            .execute()?;
        let items = parse_kubectl_list_json(&json)?;
        Ok(ResourceTree::from_items(items))
    }

    pub fn pod_logs(
        &self,
        pod: &str,
        container: Option<&str>,
        tail: Option<usize>,
        previous: bool,
    ) -> K8sResult<String> {
        self.pod_logs_command(pod, container, false, tail, previous)
            .execute()
    }

    pub fn get_yaml(&self, kind: &K8sResourceKind, name: &str) -> K8sResult<String> {
        self.get_yaml_command(kind, name).execute()
    }

    pub fn diff_yaml(&self, old_yaml: &str, new_yaml: &str) -> YamlDiff {
        diff_yaml(old_yaml, new_yaml)
    }

    pub fn apply_yaml(&self, yaml: &str, dry_run: bool) -> K8sResult<String> {
        self.apply_yaml_command(yaml, dry_run).execute()
    }
}
