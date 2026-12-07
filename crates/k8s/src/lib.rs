//! `glcode-k8s`: Kubernetes kubeconfig parser, resource tree & `kubectl`
//! operations (logs, exec, port-forward, scale, rollout restart, YAML diff &
//! apply), Helm release management, and Kustomize manifest preview
//!.

pub mod error;
pub mod helm;
pub mod kubeconfig;
pub mod resources;

pub use error::{K8sError, K8sResult};
pub use helm::{
    split_yaml_documents, HelmClient, HelmCommandSpec, HelmRelease, KustomizePreview,
    RenderedManifest,
};
pub use kubeconfig::{KubeCluster, KubeConfig, KubeContext, KubeUser};
pub use resources::{
    diff_yaml, parse_kubectl_list_json, K8sClient, K8sResourceItem, K8sResourceKind,
    KubectlCommandSpec, NamespaceResources, ResourceKindGroup, ResourceTree, YamlDiff,
    YamlDiffLine, YamlDiffLineKind,
};

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_KUBECONFIG: &str = r#"
apiVersion: v1
kind: Config
current-context: staging-eu
clusters:
- cluster:
    certificate-authority: /etc/kube/staging-ca.crt
    server: https://staging.k8s.example.com:6443
  name: staging-cluster
- name: local-kind
  cluster:
    server: https://127.0.0.1:6443
    insecure-skip-tls-verify: true
contexts:
- context:
    cluster: staging-cluster
    namespace: payments
    user: ci-deployer
  name: staging-eu
- name: kind-dev
  context:
    cluster: local-kind
    user: dev-admin
users:
- name: ci-deployer
  user:
    token: super-secret-bearer-token-do-not-leak
- name: dev-admin
  user:
    client-certificate: /home/dev/.kube/dev.crt
    client-key: /home/dev/.kube/dev.key
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: aws
      args:
        - eks
        - get-token
      env:
        - name: AWS_PROFILE
          value: staging
"#;

    #[test]
    fn parse_multi_context_kubeconfig_switch_and_namespace() {
        let mut cfg = KubeConfig::parse_yaml(SAMPLE_KUBECONFIG).unwrap();
        assert_eq!(cfg.clusters.len(), 2);
        assert_eq!(cfg.contexts.len(), 2);
        assert_eq!(cfg.users.len(), 2);

        let cur = cfg.current_context().unwrap();
        assert_eq!(cur.name, "staging-eu");
        assert_eq!(cur.cluster, "staging-cluster");
        assert_eq!(cur.user, "ci-deployer");
        assert_eq!(cfg.current_namespace(), "payments");

        let staging_cluster = cfg.cluster_for_context("staging-eu").unwrap();
        assert_eq!(
            staging_cluster.server,
            "https://staging.k8s.example.com:6443"
        );
        assert_eq!(
            staging_cluster.certificate_authority.as_deref(),
            Some("/etc/kube/staging-ca.crt")
        );
        assert!(!staging_cluster.insecure_skip_tls_verify);

        let local_cluster = cfg.cluster_for_context("kind-dev").unwrap();
        assert!(local_cluster.insecure_skip_tls_verify);

        let ci_user = cfg.user_for_context("staging-eu").unwrap();
        assert!(ci_user.has_token);

        let dev_user = cfg.user_for_context("kind-dev").unwrap();
        assert_eq!(dev_user.exec_command.as_deref(), Some("aws"));

        // Security invariant: raw bearer token is never serialized.
        let serialized = serde_json::to_string(&cfg).unwrap();
        assert!(!serialized.contains("super-secret-bearer-token-do-not-leak"));

        // Switch context and change namespace
        cfg.switch_context("kind-dev").unwrap();
        assert_eq!(cfg.current_namespace(), "default");
        cfg.set_namespace("glcode-dev").unwrap();
        assert_eq!(cfg.current_namespace(), "glcode-dev");

        assert!(cfg.switch_context("nonexistent").is_err());
    }

    #[test]
    fn parse_kubectl_pods_json_into_resource_tree_and_commands() {
        let pods_json = r#"{
            "apiVersion": "v1",
            "kind": "List",
            "items": [
                {
                    "apiVersion": "v1",
                    "kind": "Pod",
                    "metadata": {
                        "name": "auth-api-7d9f8c-abc12",
                        "namespace": "payments",
                        "uid": "uid-1",
                        "creationTimestamp": "2026-12-01T10:00:00Z",
                        "labels": { "app": "auth-api" }
                    },
                    "spec": {
                        "containers": [
                            { "name": "api" },
                            { "name": "envoy" }
                        ]
                    },
                    "status": {
                        "phase": "Running",
                        "containerStatuses": [
                            { "name": "api", "ready": true, "restartCount": 1 },
                            { "name": "envoy", "ready": true, "restartCount": 0 }
                        ]
                    }
                },
                {
                    "apiVersion": "v1",
                    "kind": "Pod",
                    "metadata": {
                        "name": "worker-0",
                        "namespace": "payments",
                        "uid": "uid-2"
                    },
                    "spec": {
                        "containers": [{ "name": "worker" }]
                    },
                    "status": {
                        "phase": "Running",
                        "containerStatuses": [
                            {
                                "name": "worker",
                                "ready": false,
                                "restartCount": 4,
                                "state": { "waiting": { "reason": "CrashLoopBackOff" } }
                            }
                        ]
                    }
                },
                {
                    "apiVersion": "apps/v1",
                    "kind": "Deployment",
                    "metadata": {
                        "name": "auth-api",
                        "namespace": "payments"
                    },
                    "spec": { "replicas": 3 },
                    "status": { "readyReplicas": 3 }
                }
            ]
        }"#;

        let items = parse_kubectl_list_json(pods_json).unwrap();
        assert_eq!(items.len(), 3);

        let tree = ResourceTree::from_items(items);
        assert_eq!(tree.total_count(), 3);
        let pods = tree.items_by_kind("payments", &K8sResourceKind::Pod);
        assert_eq!(pods.len(), 2);
        assert_eq!(pods[0].name, "auth-api-7d9f8c-abc12");
        assert_eq!(pods[0].status, "Running");
        assert_eq!(pods[0].ready.as_deref(), Some("2/2"));
        assert_eq!(pods[0].restarts, 1);
        assert_eq!(pods[0].containers, vec!["api", "envoy"]);

        assert_eq!(pods[1].name, "worker-0");
        assert_eq!(pods[1].status, "CrashLoopBackOff");
        assert_eq!(pods[1].ready.as_deref(), Some("0/1"));
        assert_eq!(pods[1].restarts, 4);

        let deploys = tree.items_by_kind("payments", &K8sResourceKind::Deployment);
        assert_eq!(deploys.len(), 1);
        assert_eq!(deploys[0].status, "Available");
        assert_eq!(deploys[0].ready.as_deref(), Some("3/3"));

        // Verify ResourceTree serializes cleanly to JSON even with CustomResource.
        let mut custom_tree = tree.clone();
        custom_tree.insert(K8sResourceItem {
            kind: K8sResourceKind::CustomResource("certificates.cert-manager.io".into()),
            name: "tls-wildcard".into(),
            namespace: "payments".into(),
            uid: None,
            status: "Ready".into(),
            ready: None,
            restarts: 0,
            created_at: None,
            labels: Default::default(),
            containers: Vec::new(),
        });
        let json_roundtrip = serde_json::to_string(&custom_tree).unwrap();
        let decoded: ResourceTree = serde_json::from_str(&json_roundtrip).unwrap();
        assert_eq!(decoded.total_count(), 4);

        // Verify kubectl command builders
        let client = K8sClient::with_context("staging-eu", Some("payments"));
        let exec = client.exec_command("auth-api-7d9f8c-abc12", Some("api"), &["/bin/sh"], true);
        assert_eq!(
            exec.args,
            vec![
                "--context",
                "staging-eu",
                "-n",
                "payments",
                "exec",
                "-it",
                "auth-api-7d9f8c-abc12",
                "-c",
                "api",
                "--",
                "/bin/sh"
            ]
        );
        let pf = client.port_forward_command("svc/auth-api", 18080, 8080);
        assert_eq!(
            pf.args,
            vec![
                "--context",
                "staging-eu",
                "-n",
                "payments",
                "port-forward",
                "svc/auth-api",
                "18080:8080"
            ]
        );
        let scale = client.scale_command(&K8sResourceKind::Deployment, "auth-api", 5);
        assert_eq!(
            scale.args,
            vec![
                "--context",
                "staging-eu",
                "-n",
                "payments",
                "scale",
                "deployments/auth-api",
                "--replicas=5"
            ]
        );
        let restart = client.rollout_restart_command(&K8sResourceKind::Deployment, "auth-api");
        assert_eq!(
            restart.args,
            vec![
                "--context",
                "staging-eu",
                "-n",
                "payments",
                "rollout",
                "restart",
                "deployments/auth-api"
            ]
        );
    }

    #[test]
    fn yaml_diff_computation() {
        let old_yaml = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: auth-api
spec:
  replicas: 2
  template:
    spec:
      containers:
        - name: api
          image: registry.example.com/auth:1.2.0
";
        let new_yaml = "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: auth-api
spec:
  replicas: 4
  template:
    spec:
      containers:
        - name: api
          image: registry.example.com/auth:1.3.0
          env:
            - name: LOG_LEVEL
              value: debug
";
        let diff = diff_yaml(old_yaml, new_yaml);
        assert!(diff.has_changes());
        assert_eq!(diff.removed_count, 2);
        assert_eq!(diff.added_count, 5);
        assert!(diff.unified.contains("-  replicas: 2"));
        assert!(diff.unified.contains("+  replicas: 4"));
        assert!(diff.unified.contains("+              value: debug"));

        let same = diff_yaml(old_yaml, old_yaml);
        assert!(!same.has_changes());
    }

    #[test]
    fn helm_release_json_and_kustomize_multidoc_split() {
        let helm_json = r#"[
            {
                "name": "ingress-nginx",
                "namespace": "ingress",
                "revision": "4",
                "updated": "2026-12-01 09:15:00.123 +0000 UTC",
                "status": "deployed",
                "chart": "ingress-nginx-4.11.2",
                "app_version": "1.11.2"
            },
            {
                "name": "payments-api",
                "namespace": "payments",
                "revision": 12,
                "updated": "2026-12-01 11:00:00.000 +0000 UTC",
                "status": "deployed",
                "chart": "payments-api-2.4.0",
                "app_version": "2.4.0"
            }
        ]"#;

        let releases = HelmClient::parse_releases_json(helm_json).unwrap();
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].name, "ingress-nginx");
        assert_eq!(releases[0].revision, 4);
        assert_eq!(releases[1].revision, 12);

        let helm = HelmClient::with_context("staging-eu", Some("payments"));
        let upgrade = helm.upgrade_command(
            "payments-api",
            "./charts/payments",
            &["values-staging.yaml"],
            &[("image.tag".into(), "2.5.0".into())],
            true,
        );
        assert_eq!(upgrade.program, "helm");
        assert_eq!(
            upgrade.args,
            vec![
                "--kube-context",
                "staging-eu",
                "--namespace",
                "payments",
                "upgrade",
                "--install",
                "payments-api",
                "./charts/payments",
                "-f",
                "values-staging.yaml",
                "--set",
                "image.tag=2.5.0"
            ]
        );
        let rollback = helm.rollback_command("payments-api", 11);
        assert_eq!(
            rollback.args,
            vec![
                "--kube-context",
                "staging-eu",
                "--namespace",
                "payments",
                "rollback",
                "payments-api",
                "11"
            ]
        );

        let rendered = r#"
---
apiVersion: v1
kind: ConfigMap
metadata:
  labels:
    name: should-not-override-metadata-name
  name: app-config
  namespace: payments
data:
  MODE: production
---
# Comment before second doc
apiVersion: apps/v1
kind: Deployment
metadata:
  name: payments-api
  namespace: payments
spec:
  replicas: 2
---
apiVersion: v1
kind: Service
metadata:
  name: payments-svc
  namespace: payments
spec:
  type: ClusterIP
"#;
        let preview = KustomizePreview::parse_rendered_yaml("deploy/overlays/staging", rendered);
        assert_eq!(preview.manifests.len(), 3);
        assert_eq!(preview.manifests[0].kind, K8sResourceKind::ConfigMap);
        assert_eq!(preview.manifests[0].name.as_deref(), Some("app-config"));
        assert_eq!(preview.manifests[1].kind, K8sResourceKind::Deployment);
        assert_eq!(preview.manifests[1].name.as_deref(), Some("payments-api"));
        assert_eq!(preview.manifests[2].kind, K8sResourceKind::Service);
        assert_eq!(preview.manifests[2].namespace.as_deref(), Some("payments"));

        let tree = preview.to_resource_tree();
        assert_eq!(tree.total_count(), 3);

        let render_cmd = KustomizePreview::render_command("deploy/overlays/staging", true);
        assert_eq!(render_cmd.program, "kubectl");
        assert_eq!(
            render_cmd.args,
            vec!["kustomize", "deploy/overlays/staging"]
        );
    }
}
