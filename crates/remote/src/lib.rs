pub mod devcontainer;
pub mod protocol;
pub mod ssh;
pub mod wsl;

pub use devcontainer::{
    strip_jsonc_comments, DevContainerBuild, DevContainerConfig, DevContainerError,
    DevContainerMode, DockerComposeFile, ForwardPort, LifecycleCommand,
};
pub use protocol::{
    read_frame, write_frame, FileChangeKind, ProtocolError, RemoteFindMatch, RemoteGitFile,
    RemoteSearchHit, RpcEnvelope, RpcMessage, RpcNotification, RpcRequest, RpcResponse,
    SearchScope, MAX_FRAME_BYTES, PROTOCOL_VERSION,
};
pub use ssh::{
    parse_remote_uri, SshCommandSpec, SshError, SshPortForward, SshRemoteBackend, SshTarget,
    REMOTE_SSH_SCHEME,
};
pub use wsl::{
    build_wsl_command, build_wsl_host_command, parse_wsl_list_verbose, windows_to_wsl_path,
    wsl_to_windows_path, TranslatedWslPath, WslCommandSpec, WslDistro, WslError, WslState,
};

/// Crate version string.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
