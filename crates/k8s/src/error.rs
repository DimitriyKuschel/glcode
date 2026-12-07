//! Error types for `glcode-k8s`.

use thiserror::Error;

pub type K8sResult<T> = Result<T, K8sError>;

#[derive(Debug, Error)]
pub enum K8sError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("kubeconfig parse error: {0}")]
    KubeConfigParse(String),

    #[error("kubeconfig file not found")]
    KubeConfigNotFound,

    #[error("Kubernetes context not found: {0}")]
    ContextNotFound(String),

    #[error("no active Kubernetes context selected")]
    NoActiveContext,

    #[error("command failed ({program}): {stderr}")]
    CommandFailed { program: String, stderr: String },
}
