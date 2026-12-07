//! DAP JSON-RPC framing (`Content-Length: N\r\n\r\n<json>`) and transport layer
//! supporting stdio child processes, outbound TCP, and inbound TCP listener
//! connections (for Xdebug 3 / reverse-attach workflows).

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::DapError;

/// Upper safety bound for a single DAP message payload (64 MiB).
const MAX_DAP_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// A Debug Adapter Protocol message (`request`, `response`, or `event`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DapMessage {
    Request(DapRequest),
    Response(DapResponse),
    Event(DapEvent),
}

/// A DAP request sent by the client (or reverse-request from adapter).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DapRequest {
    pub seq: i64,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Value>,
}

/// A DAP response matching a prior request by `request_seq`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DapResponse {
    pub seq: i64,
    pub request_seq: i64,
    pub success: bool,
    pub command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

/// An asynchronous DAP event emitted by the debug adapter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DapEvent {
    pub seq: i64,
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

impl DapMessage {
    pub fn request(seq: i64, command: impl Into<String>, arguments: Option<Value>) -> Self {
        Self::Request(DapRequest {
            seq,
            command: command.into(),
            arguments,
        })
    }

    pub fn response_ok(
        seq: i64,
        request_seq: i64,
        command: impl Into<String>,
        body: Option<Value>,
    ) -> Self {
        Self::Response(DapResponse {
            seq,
            request_seq,
            success: true,
            command: command.into(),
            message: None,
            body,
        })
    }

    pub fn response_err(
        seq: i64,
        request_seq: i64,
        command: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Response(DapResponse {
            seq,
            request_seq,
            success: false,
            command: command.into(),
            message: Some(message.into()),
            body: None,
        })
    }

    pub fn event(seq: i64, event: impl Into<String>, body: Option<Value>) -> Self {
        Self::Event(DapEvent {
            seq,
            event: event.into(),
            body,
        })
    }
}

/// Encodes and writes a DAP message using standard `Content-Length` framing.
pub fn write_frame<W: Write>(writer: &mut W, msg: &DapMessage) -> Result<(), DapError> {
    let payload = serde_json::to_vec(msg)?;
    write!(writer, "Content-Length: {}\r\n\r\n", payload.len())?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
}

/// Reads a single framed DAP message from `reader`.
///
/// Returns `Ok(None)` if the stream cleanly hits EOF before any header bytes are read.
pub fn read_frame<R: BufRead>(reader: &mut R) -> Result<Option<DapMessage>, DapError> {
    let mut content_length: Option<usize> = None;
    let mut saw_any_header = false;
    let mut line = String::new();

    loop {
        line.clear();
        let bytes_read = reader.read_line(&mut line)?;
        if bytes_read == 0 {
            if !saw_any_header {
                return Ok(None);
            }
            return Err(DapError::UnexpectedEof("DAP headers".to_string()));
        }

        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if saw_any_header {
                break;
            }
            // Ignore spurious leading blank lines before a frame.
            continue;
        }

        saw_any_header = true;
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                let len = value.trim().parse::<usize>().map_err(|_| {
                    DapError::Protocol(format!("invalid Content-Length value: {}", value.trim()))
                })?;
                if len > MAX_DAP_FRAME_BYTES {
                    return Err(DapError::Protocol(format!(
                        "Content-Length {len} exceeds maximum allowed {MAX_DAP_FRAME_BYTES}"
                    )));
                }
                content_length = Some(len);
            }
        } else {
            return Err(DapError::Protocol(format!(
                "invalid DAP header line: {trimmed}"
            )));
        }
    }

    let len = content_length
        .ok_or_else(|| DapError::Protocol("missing Content-Length header".to_string()))?;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).map_err(|err| {
        if err.kind() == io::ErrorKind::UnexpectedEof {
            DapError::UnexpectedEof(format!("DAP payload ({len} bytes)"))
        } else {
            DapError::Io(err)
        }
    })?;

    let msg: DapMessage = serde_json::from_slice(&body)?;
    Ok(Some(msg))
}

/// Incoming TCP listener for reverse-attach debuggers (such as Xdebug 3 or container attach).
pub struct DapTcpListener {
    listener: TcpListener,
}

impl DapTcpListener {
    /// Binds a TCP listener on the requested address (e.g. `"0.0.0.0:9003"` or `"127.0.0.1:0"`).
    pub fn bind<A: ToSocketAddrs>(addr: A) -> Result<Self, DapError> {
        let listener = TcpListener::bind(addr)?;
        Ok(Self { listener })
    }

    /// Returns the local socket address bound by this listener.
    pub fn local_addr(&self) -> Result<SocketAddr, DapError> {
        Ok(self.listener.local_addr()?)
    }

    /// Configures non-blocking mode on the underlying listener.
    pub fn set_nonblocking(&self, nonblocking: bool) -> Result<(), DapError> {
        self.listener.set_nonblocking(nonblocking)?;
        Ok(())
    }

    /// Accepts one incoming TCP connection and wraps it in a `DapTransport`.
    pub fn accept(&self) -> Result<(DapTransport, SocketAddr), DapError> {
        let (stream, peer) = self.listener.accept()?;
        let transport = DapTransport::from_tcp_stream(stream)?;
        Ok((transport, peer))
    }
}

/// Bidirectional transport for DAP messages over stdio, TCP, or custom streams.
pub enum DapTransport {
    Stdio {
        child: Child,
        stdin: ChildStdin,
        stdout: BufReader<ChildStdout>,
    },
    Tcp {
        reader: BufReader<TcpStream>,
        writer: TcpStream,
    },
    Custom {
        reader: Box<dyn BufRead + Send>,
        writer: Box<dyn Write + Send>,
    },
}

impl DapTransport {
    /// Spawns a debug adapter subprocess communicating over stdin/stdout.
    pub fn spawn_stdio(
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        env: &BTreeMap<String, String>,
    ) -> Result<Self, DapError> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        if !env.is_empty() {
            cmd.envs(env);
        }
        let child = cmd.spawn()?;
        Self::from_child(child)
    }

    /// Wraps an already-spawned child process whose stdin and stdout are piped.
    pub fn from_child(mut child: Child) -> Result<Self, DapError> {
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DapError::Config("child process stdin is not piped".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DapError::Config("child process stdout is not piped".to_string()))?;
        Ok(Self::Stdio {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    /// Connects to a DAP server listening on a TCP address (e.g. `dlv dap --listen`, `codelldb`).
    pub fn connect_tcp<A: ToSocketAddrs>(addr: A) -> Result<Self, DapError> {
        let stream = TcpStream::connect(addr)?;
        Self::from_tcp_stream(stream)
    }

    /// Wraps an existing `TcpStream` (outbound or accepted from a `DapTcpListener`).
    pub fn from_tcp_stream(stream: TcpStream) -> Result<Self, DapError> {
        let _ = stream.set_nodelay(true);
        let reader_stream = stream.try_clone()?;
        Ok(Self::Tcp {
            reader: BufReader::new(reader_stream),
            writer: stream,
        })
    }

    /// Binds a TCP listener and waits for a single incoming connection (e.g. Xdebug / reverse attach).
    pub fn listen_and_accept_tcp<A: ToSocketAddrs>(
        addr: A,
    ) -> Result<(Self, SocketAddr), DapError> {
        let listener = DapTcpListener::bind(addr)?;
        listener.accept()
    }

    /// Builds a transport over arbitrary boxed `BufRead` and `Write` endpoints.
    pub fn from_custom(reader: Box<dyn BufRead + Send>, writer: Box<dyn Write + Send>) -> Self {
        Self::Custom { reader, writer }
    }

    /// Sets read/write timeouts when backed by a TCP stream.
    pub fn set_timeouts(
        &mut self,
        read: Option<Duration>,
        write: Option<Duration>,
    ) -> Result<(), DapError> {
        if let Self::Tcp { reader, writer } = self {
            reader.get_ref().set_read_timeout(read)?;
            writer.set_write_timeout(write)?;
        }
        Ok(())
    }

    /// Sends one framed DAP message over the transport.
    pub fn send(&mut self, msg: &DapMessage) -> Result<(), DapError> {
        match self {
            Self::Stdio { stdin, .. } => write_frame(stdin, msg),
            Self::Tcp { writer, .. } => write_frame(writer, msg),
            Self::Custom { writer, .. } => write_frame(writer, msg),
        }
    }

    /// Receives one framed DAP message from the transport (`Ok(None)` on clean EOF).
    pub fn recv(&mut self) -> Result<Option<DapMessage>, DapError> {
        match self {
            Self::Stdio { stdout, .. } => read_frame(stdout),
            Self::Tcp { reader, .. } => read_frame(reader),
            Self::Custom { reader, .. } => read_frame(reader),
        }
    }

    /// Cleanly shuts down the underlying stream or child process.
    pub fn shutdown(&mut self) {
        match self {
            Self::Stdio { child, .. } => {
                let _ = child.kill();
                let _ = child.wait();
            }
            Self::Tcp { writer, .. } => {
                let _ = writer.shutdown(Shutdown::Both);
            }
            Self::Custom { writer, .. } => {
                let _ = writer.flush();
            }
        }
    }
}

impl Drop for DapTransport {
    fn drop(&mut self) {
        if let Self::Stdio { child, .. } = self {
            if let Ok(None) = child.try_wait() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Cursor;
    use std::thread;

    #[test]
    fn framing_roundtrip_request_response_event() {
        let messages = vec![
            DapMessage::request(1, "initialize", Some(json!({"adapterID": "go"}))),
            DapMessage::response_ok(
                2,
                1,
                "initialize",
                Some(json!({"supportsConfigurationDoneRequest": true})),
            ),
            DapMessage::event(
                3,
                "stopped",
                Some(json!({"reason": "breakpoint", "threadId": 1})),
            ),
        ];

        let mut wire = Vec::new();
        for msg in &messages {
            write_frame(&mut wire, msg).expect("write frame");
        }

        let mut cursor = Cursor::new(wire);
        let mut decoded = Vec::new();
        while let Some(msg) = read_frame(&mut cursor).expect("read frame") {
            decoded.push(msg);
        }

        assert_eq!(decoded, messages);
    }

    #[test]
    fn framing_accepts_extra_headers_and_case_insensitive_length() {
        let body = r#"{"seq":7,"type":"event","event":"initialized"}"#;
        let raw = format!(
            "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\ncontent-length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let mut cursor = Cursor::new(raw.into_bytes());
        let msg = read_frame(&mut cursor).expect("read").expect("some msg");
        assert_eq!(msg, DapMessage::event(7, "initialized", None));
    }

    #[test]
    fn tcp_listener_and_client_transport_roundtrip() {
        let listener = DapTcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local addr");

        let server = thread::spawn(move || {
            let (mut srv, _peer) = listener.accept().expect("accept");
            let req = srv.recv().expect("recv").expect("req");
            assert!(matches!(req, DapMessage::Request(ref r) if r.command == "threads"));
            srv.send(&DapMessage::response_ok(
                10,
                1,
                "threads",
                Some(json!({"threads": [{"id": 1, "name": "main"}]})),
            ))
            .expect("send");
        });

        let mut client = DapTransport::connect_tcp(addr).expect("connect");
        client
            .send(&DapMessage::request(1, "threads", None))
            .expect("send req");
        let resp = client.recv().expect("recv resp").expect("some resp");
        match resp {
            DapMessage::Response(r) => {
                assert!(r.success);
                assert_eq!(r.request_seq, 1);
            }
            other => panic!("expected response, got {other:?}"),
        }

        server.join().expect("server thread");
    }
}
