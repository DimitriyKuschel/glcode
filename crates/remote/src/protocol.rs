use std::io::{ErrorKind, Read, Write};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Current binary RPC protocol version shared between UI and workspace host.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum accepted single frame payload size (64 MiB) to guard against OOM/corrupt headers.
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// Errors returned while framing, decoding, or validating RPC messages.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("RPC transport closed cleanly at frame boundary")]
    ConnectionClosed,
    #[error("RPC frame payload is empty (0 bytes)")]
    EmptyFrame,
    #[error("RPC frame size {actual} exceeds maximum allowed {max} bytes")]
    FrameTooLarge { actual: usize, max: usize },
    #[error("RPC protocol version mismatch: expected {expected}, received {actual}")]
    VersionMismatch { expected: u32, actual: u32 },
    #[error("binary codec error: {0}")]
    Codec(#[from] bincode::Error),
    #[error("transport I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Top-level versioned binary RPC envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RpcEnvelope {
    pub protocol_version: u32,
    pub request_id: u64,
    pub message: RpcMessage,
}

impl RpcEnvelope {
    pub fn request(request_id: u64, request: RpcRequest) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id,
            message: RpcMessage::Request(request),
        }
    }

    pub fn response(request_id: u64, response: RpcResponse) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id,
            message: RpcMessage::Response(response),
        }
    }

    pub fn notification(notification: RpcNotification) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id: 0,
            message: RpcMessage::Notification(notification),
        }
    }
}

/// Payload discriminator inside [`RpcEnvelope`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RpcMessage {
    Request(RpcRequest),
    Response(RpcResponse),
    Notification(RpcNotification),
}

/// Search Everywhere scope filter transmitted over RPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SearchScope {
    All,
    Files,
    Symbols,
    Classes,
    Actions,
}

/// UI -> Core workspace host RPC requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RpcRequest {
    Ping,
    OpenWorkspace {
        path: String,
    },
    ReadFile {
        rel_path: String,
    },
    WriteFile {
        rel_path: String,
        content: String,
    },
    SearchEverywhere {
        query: String,
        scope: SearchScope,
        dumb_mode: bool,
        limit: usize,
    },
    FindInFiles {
        pattern: String,
        regex: bool,
        case_sensitive: bool,
    },
    ListFiles,
    RunCommand {
        program: String,
        args: Vec<String>,
        cwd: Option<String>,
    },
    GitStatus,
    Shutdown,
}

/// Single Search Everywhere match serialized over binary RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSearchHit {
    pub kind: String,
    pub name: String,
    pub rel_path: String,
    pub line: Option<u32>,
    pub score: i32,
}

/// Single Find in Files match serialized over binary RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFindMatch {
    pub rel_path: String,
    pub line: u32,
    pub column: u32,
    pub line_text: String,
}

/// Git working tree file status entry serialized over binary RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteGitFile {
    pub rel_path: String,
    pub status: String,
    pub staged: bool,
}

/// Core workspace host -> UI RPC responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RpcResponse {
    Pong {
        server_version: String,
        protocol_version: u32,
    },
    WorkspaceOpened {
        root: String,
        file_count: usize,
        symbol_count: usize,
    },
    FileContent {
        rel_path: String,
        content: String,
    },
    Ok,
    SearchResults(Vec<RemoteSearchHit>),
    FindResults(Vec<RemoteFindMatch>),
    FileList(Vec<String>),
    CommandOutput {
        exit_code: i32,
        stdout: String,
        stderr: String,
    },
    GitFiles(Vec<RemoteGitFile>),
    Error {
        code: u32,
        message: String,
    },
}

/// File change notification category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FileChangeKind {
    Created,
    Modified,
    Deleted,
}

/// Asynchronous Core -> UI notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RpcNotification {
    IndexingProgress {
        indexed_files: u64,
        total_files: u64,
        phase: String,
    },
    FileChanged {
        rel_path: String,
        kind: FileChangeKind,
    },
    DiagnosticsUpdated {
        rel_path: String,
        error_count: u32,
        warning_count: u32,
    },
    Log {
        level: String,
        message: String,
    },
}

/// Write a length-prefixed binary `bincode` RPC frame to any [`Write`] transport
/// (in-memory buffer, stdio pipe, or TCP socket).
pub fn write_frame<W: Write>(writer: &mut W, envelope: &RpcEnvelope) -> Result<(), ProtocolError> {
    let payload = bincode::serialize(envelope)?;
    if payload.is_empty() {
        return Err(ProtocolError::EmptyFrame);
    }
    if payload.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            actual: payload.len(),
            max: MAX_FRAME_BYTES,
        });
    }

    let len_prefix = (payload.len() as u32).to_be_bytes();
    writer.write_all(&len_prefix)?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
}

/// Read a length-prefixed binary `bincode` RPC frame from any [`Read`] transport,
/// enforcing [`MAX_FRAME_BYTES`] before allocation and checking [`PROTOCOL_VERSION`].
pub fn read_frame<R: Read>(reader: &mut R) -> Result<RpcEnvelope, ProtocolError> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::UnexpectedEof => {
            return Err(ProtocolError::ConnectionClosed);
        }
        Err(e) => return Err(ProtocolError::Io(e)),
    }

    let frame_len = u32::from_be_bytes(len_buf) as usize;
    if frame_len == 0 {
        return Err(ProtocolError::EmptyFrame);
    }
    if frame_len > MAX_FRAME_BYTES {
        return Err(ProtocolError::FrameTooLarge {
            actual: frame_len,
            max: MAX_FRAME_BYTES,
        });
    }

    let mut payload = vec![0u8; frame_len];
    reader.read_exact(&mut payload)?;

    let envelope: RpcEnvelope = bincode::deserialize(&payload)?;
    if envelope.protocol_version != PROTOCOL_VERSION {
        return Err(ProtocolError::VersionMismatch {
            expected: PROTOCOL_VERSION,
            actual: envelope.protocol_version,
        });
    }

    Ok(envelope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    #[test]
    fn binary_rpc_envelope_framing_roundtrip_in_memory() {
        let messages = vec![
            RpcEnvelope::request(1, RpcRequest::Ping),
            RpcEnvelope::response(
                1,
                RpcResponse::Pong {
                    server_version: "0.1.0".into(),
                    protocol_version: PROTOCOL_VERSION,
                },
            ),
            RpcEnvelope::request(
                2,
                RpcRequest::SearchEverywhere {
                    query: "UserSvc".into(),
                    scope: SearchScope::Symbols,
                    dumb_mode: false,
                    limit: 50,
                },
            ),
            RpcEnvelope::response(
                2,
                RpcResponse::SearchResults(vec![RemoteSearchHit {
                    kind: "struct".into(),
                    name: "UserService".into(),
                    rel_path: "internal/user/service.go".into(),
                    line: Some(18),
                    score: 980,
                }]),
            ),
            RpcEnvelope::request(
                3,
                RpcRequest::OpenWorkspace {
                    path: "/srv/player-v2".into(),
                },
            ),
            RpcEnvelope::response(
                3,
                RpcResponse::WorkspaceOpened {
                    root: "/srv/player-v2".into(),
                    file_count: 2670,
                    symbol_count: 41200,
                },
            ),
            RpcEnvelope::request(
                4,
                RpcRequest::ReadFile {
                    rel_path: "go.mod".into(),
                },
            ),
            RpcEnvelope::response(
                4,
                RpcResponse::FileContent {
                    rel_path: "go.mod".into(),
                    content: "module example.com/app\n".into(),
                },
            ),
            RpcEnvelope::request(
                5,
                RpcRequest::WriteFile {
                    rel_path: "README.md".into(),
                    content: "# GLCode\n".into(),
                },
            ),
            RpcEnvelope::request(
                6,
                RpcRequest::FindInFiles {
                    pattern: "func Test.*".into(),
                    regex: true,
                    case_sensitive: true,
                },
            ),
            RpcEnvelope::response(
                6,
                RpcResponse::FindResults(vec![RemoteFindMatch {
                    rel_path: "auth_test.go".into(),
                    line: 12,
                    column: 1,
                    line_text: "func TestLogin(t *testing.T) {".into(),
                }]),
            ),
            RpcEnvelope::request(7, RpcRequest::ListFiles),
            RpcEnvelope::response(
                7,
                RpcResponse::FileList(vec!["go.mod".into(), "main.go".into()]),
            ),
            RpcEnvelope::request(
                8,
                RpcRequest::RunCommand {
                    program: "go".into(),
                    args: vec!["test".into(), "./...".into()],
                    cwd: None,
                },
            ),
            RpcEnvelope::response(
                8,
                RpcResponse::CommandOutput {
                    exit_code: 0,
                    stdout: "ok\n".into(),
                    stderr: String::new(),
                },
            ),
            RpcEnvelope::response(
                9,
                RpcResponse::Error {
                    code: 404,
                    message: "file not found".into(),
                },
            ),
            RpcEnvelope::notification(RpcNotification::IndexingProgress {
                indexed_files: 120,
                total_files: 295,
                phase: "trigrams".into(),
            }),
        ];

        let mut wire = Vec::new();
        for env in &messages {
            write_frame(&mut wire, env).expect("write frame");
        }

        let mut reader = Cursor::new(wire);
        for expected in &messages {
            let decoded = read_frame(&mut reader).expect("read frame");
            assert_eq!(&decoded, expected);
        }

        // EOF at clean frame boundary yields ConnectionClosed
        assert!(matches!(
            read_frame(&mut reader),
            Err(ProtocolError::ConnectionClosed)
        ));
    }

    #[test]
    fn rejects_protocol_version_mismatch_and_oversized_frame() {
        let mismatched = RpcEnvelope {
            protocol_version: PROTOCOL_VERSION + 99,
            request_id: 42,
            message: RpcMessage::Request(RpcRequest::Ping),
        };
        let mut wire = Vec::new();
        write_frame(&mut wire, &mismatched).expect("write raw frame");

        let mut cursor = Cursor::new(wire);
        let err = read_frame(&mut cursor).unwrap_err();
        assert!(matches!(
            err,
            ProtocolError::VersionMismatch {
                expected: PROTOCOL_VERSION,
                actual
            } if actual == PROTOCOL_VERSION + 99
        ));

        // Oversized length header is rejected BEFORE allocation
        let huge_header = ((MAX_FRAME_BYTES as u32) + 1).to_be_bytes();
        let mut bad_stream = Cursor::new(huge_header);
        let err = read_frame(&mut bad_stream).unwrap_err();
        assert!(matches!(err, ProtocolError::FrameTooLarge { .. }));
    }

    #[test]
    fn live_tcp_loopback_rpc_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");

            let req1 = read_frame(&mut stream).expect("read ping");
            assert_eq!(req1.request_id, 1);
            assert_eq!(req1.message, RpcMessage::Request(RpcRequest::Ping));
            write_frame(
                &mut stream,
                &RpcEnvelope::response(
                    1,
                    RpcResponse::Pong {
                        server_version: "0.1.0".into(),
                        protocol_version: PROTOCOL_VERSION,
                    },
                ),
            )
            .expect("write pong");

            let req2 = read_frame(&mut stream).expect("read git status");
            assert_eq!(req2.request_id, 2);
            assert_eq!(req2.message, RpcMessage::Request(RpcRequest::GitStatus));
            write_frame(
                &mut stream,
                &RpcEnvelope::response(
                    2,
                    RpcResponse::GitFiles(vec![RemoteGitFile {
                        rel_path: "main.go".into(),
                        status: "M".into(),
                        staged: true,
                    }]),
                ),
            )
            .expect("write git files");

            let req3 = read_frame(&mut stream).expect("read shutdown");
            assert_eq!(req3.message, RpcMessage::Request(RpcRequest::Shutdown));
            write_frame(
                &mut stream,
                &RpcEnvelope::response(req3.request_id, RpcResponse::Ok),
            )
            .expect("write ok");
        });

        let mut client = TcpStream::connect(addr).expect("connect loopback");
        write_frame(&mut client, &RpcEnvelope::request(1, RpcRequest::Ping)).expect("send ping");
        let resp1 = read_frame(&mut client).expect("recv pong");
        assert_eq!(
            resp1.message,
            RpcMessage::Response(RpcResponse::Pong {
                server_version: "0.1.0".into(),
                protocol_version: PROTOCOL_VERSION,
            })
        );

        write_frame(&mut client, &RpcEnvelope::request(2, RpcRequest::GitStatus))
            .expect("send git status");
        let resp2 = read_frame(&mut client).expect("recv git files");
        assert_eq!(
            resp2.message,
            RpcMessage::Response(RpcResponse::GitFiles(vec![RemoteGitFile {
                rel_path: "main.go".into(),
                status: "M".into(),
                staged: true,
            }]))
        );

        write_frame(&mut client, &RpcEnvelope::request(3, RpcRequest::Shutdown))
            .expect("send shutdown");
        let resp3 = read_frame(&mut client).expect("recv ok");
        assert_eq!(resp3.message, RpcMessage::Response(RpcResponse::Ok));

        server.join().expect("server thread finished cleanly");
    }
}
