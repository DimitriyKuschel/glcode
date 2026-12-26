//! Built-in web server for previewing project pages in a browser (Open In → Browser).
//!
//! Pages opened from `file://` cannot load ES modules, `fetch()` project files or resolve
//! root-relative URLs such as `/assets/app.js`. The server serves one directory of the project
//! at `/` on 127.0.0.1 and allows only what a preview needs:
//! - `GET` and `HEAD`;
//! - a `Host` header naming the loopback address, so that a web page cannot read project files
//!   through DNS rebinding (it sends its own host name);
//! - no CORS headers, so that pages of other origins cannot read the responses, and
//!   `Cross-Origin-Resource-Policy: same-origin`, so that they cannot run a project script or
//!   embed a project file with `<script>` or `<img>` either;
//! - files inside the served directory, symlink targets included, and none of the hidden ones
//!   (`.git`, `.env`);
//! - `Cache-Control: no-store`, so that a reload shows the file as saved.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Ports tried after the configured one when it is busy, before the OS picks one.
const PORT_FALLBACKS: u16 = 10;
/// How long a kept-alive connection waits for its next request.
const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// Limit for the request line and headers together.
const MAX_HEAD_BYTES: u64 = 16 * 1024;

/// Whether Open In → Browser applies to `path`: pages and SVG images.
pub fn is_previewable(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["html", "htm", "xhtml", "svg"]
            .iter()
            .any(|p| e.eq_ignore_ascii_case(p))
    })
}

/// The directory to serve for a project: `setting` (the `web_server.root` option) relative to
/// `project_root`, or the project root when it is empty. The option can come from the
/// repository's `.glcode/settings.toml`, so the directory must be inside the project.
pub fn document_root(project_root: &Path, setting: &str) -> io::Result<PathBuf> {
    let project = project_root.canonicalize()?;
    let dir = project.join(setting.trim()).canonicalize()?;
    if dir.starts_with(&project) && dir.is_dir() {
        Ok(dir)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "web_server.root `{}` is not a directory inside the project",
                setting.trim()
            ),
        ))
    }
}

/// A running server. Dropping it stops accepting connections.
pub struct StaticServer {
    addr: SocketAddr,
    root: PathBuf,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl StaticServer {
    /// Serves `root` at `http://127.0.0.1:<port>/`. When `port` is busy, the server takes the
    /// first free one of the next ten ports, then any port the OS picks; `port` 0 means any.
    pub fn start(root: &Path, port: u16) -> io::Result<Self> {
        let root = root.canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a directory", root.display()),
            ));
        }
        let listener = bind(port)?;
        let addr = listener.local_addr()?;
        let stop = Arc::new(AtomicBool::new(false));
        let accept = {
            let (root, stop) = (Arc::<Path>::from(root.as_path()), Arc::clone(&stop));
            thread::Builder::new()
                .name("glcode-web-server".into())
                .spawn(move || accept_loop(&listener, &root, &stop))?
        };
        Ok(Self {
            addr,
            root,
            stop,
            accept: Some(accept),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// The served directory, canonicalized.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The URL of `file`, or `None` when the server does not serve it: it is missing, outside
    /// the served directory or hidden, or its path is not UTF-8.
    pub fn url_for(&self, file: &Path) -> Option<String> {
        let canonical = file.canonicalize().ok()?;
        let path = url_path(served_rel(&self.root, &canonical)?)?;
        Some(format!("http://{}{path}", self.addr))
    }
}

impl Drop for StaticServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // `accept` blocks until a connection comes in: this one wakes it up to see `stop`.
        // Without it the thread would never end, so joining is safe only after it connects.
        if TcpStream::connect_timeout(&self.addr, Duration::from_secs(1)).is_ok() {
            if let Some(accept) = self.accept.take() {
                let _ = accept.join();
            }
        }
    }
}

fn bind(port: u16) -> io::Result<TcpListener> {
    if port != 0 {
        for candidate in port..=port.saturating_add(PORT_FALLBACKS) {
            if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, candidate)) {
                return Ok(listener);
            }
        }
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
}

fn accept_loop(listener: &TcpListener, root: &Arc<Path>, stop: &Arc<AtomicBool>) {
    for stream in listener.incoming() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = stream else {
            // Such as running out of file descriptors: retrying at once would spin.
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        let (root, stop) = (Arc::clone(root), Arc::clone(stop));
        let _ = thread::Builder::new()
            .name("glcode-web-conn".into())
            .spawn(move || serve_connection(stream, &root, &stop));
    }
}

fn serve_connection(stream: TcpStream, root: &Path, stop: &AtomicBool) {
    let _ = stream.set_read_timeout(Some(IDLE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let mut writer = stream;
    while !stop.load(Ordering::SeqCst) {
        let request = match read_request(&mut reader) {
            Ok(Some(request)) => request,
            Ok(None) => return,
            Err(()) => {
                let _ = send(&mut writer, Reply::text(400), false, false);
                return;
            }
        };
        // Dropped while this connection waited: the browser must not get the old root's files.
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let reply = respond(root, &request);
        let keep_alive = request.keep_alive && !matches!(reply.status, 400 | 403 | 405);
        if send(&mut writer, reply, request.method == "HEAD", keep_alive).is_err() || !keep_alive {
            return;
        }
    }
}

#[derive(Debug)]
struct Request {
    method: String,
    target: String,
    host: Option<String>,
    keep_alive: bool,
}

/// Reads the next request head. `Ok(None)`: the client closed the connection or went idle.
/// A request body is not read, so a request that has one ends the connection.
fn read_request(reader: &mut impl BufRead) -> Result<Option<Request>, ()> {
    let mut head = reader.by_ref().take(MAX_HEAD_BYTES);
    let mut line = String::new();
    // Clients may send empty lines before a request (RFC 9112, section 2.2).
    loop {
        line.clear();
        match head.read_line(&mut line) {
            Ok(0) | Err(_) => return Ok(None),
            Ok(_) if !line.ends_with('\n') => return Err(()),
            Ok(_) if line.trim_end().is_empty() => continue,
            Ok(_) => break,
        }
    }
    let mut parts = line.trim_end().split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(());
    };
    if !version.starts_with("HTTP/1.") {
        return Err(());
    }
    let http_1_1 = version == "HTTP/1.1";
    let mut request = Request {
        method: method.to_string(),
        target: target.to_string(),
        host: None,
        keep_alive: false,
    };
    let mut connection = String::new();
    let mut has_body = false;
    loop {
        line.clear();
        match head.read_line(&mut line) {
            Ok(_) if !line.ends_with('\n') => return Err(()),
            Err(_) => return Err(()),
            Ok(_) => {}
        }
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').ok_or(())?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("host") {
            // RFC 9112, section 3.2: a request with two `Host` headers is invalid.
            if request.host.replace(value.to_string()).is_some() {
                return Err(());
            }
        } else if name.eq_ignore_ascii_case("connection") {
            connection = value.to_ascii_lowercase();
        } else if name.eq_ignore_ascii_case("transfer-encoding")
            || (name.eq_ignore_ascii_case("content-length") && value != "0")
        {
            has_body = true;
        }
    }
    request.keep_alive = !has_body
        && if http_1_1 {
            !connection.contains("close")
        } else {
            connection.contains("keep-alive")
        };
    Ok(Some(request))
}

#[derive(Debug)]
struct Reply {
    status: u16,
    content_type: &'static str,
    location: Option<String>,
    body: Body,
}

#[derive(Debug)]
enum Body {
    Text(&'static str),
    File(File, u64),
}

impl Reply {
    fn text(status: u16) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            location: None,
            body: Body::Text(reason(status)),
        }
    }
}

fn respond(root: &Path, request: &Request) -> Reply {
    let target = &request.target;
    // Only the origin form (`/path?query`), and only ASCII without spaces or control
    // characters, which also keeps the target safe to echo in `Location`.
    if !target.starts_with('/') || !target.bytes().all(|b| b.is_ascii_graphic()) {
        return Reply::text(400);
    }
    if !request.host.as_deref().is_some_and(is_loopback_host) {
        return Reply::text(403);
    }
    if request.method != "GET" && request.method != "HEAD" {
        return Reply::text(405);
    }
    let raw_path = target.split(['?', '#']).next().unwrap_or_default();
    let Some(path) = percent_decode(raw_path) else {
        return Reply::text(400);
    };
    let Some(mut found) = lookup(root, &path) else {
        return Reply::text(404);
    };
    if found.is_dir() {
        if !raw_path.ends_with('/') {
            // Built from the resolved directory, not from the request: `//docs` would become
            // `Location: //docs/`, which browsers read as the host `docs`.
            let Some(mut location) = served_rel(root, &found).and_then(url_path) else {
                return Reply::text(404);
            };
            if !location.ends_with('/') {
                location.push('/');
            }
            location.push_str(&target[raw_path.len()..]);
            return Reply {
                location: Some(location),
                ..Reply::text(301)
            };
        }
        match lookup(root, &format!("{path}/index.html")) {
            Some(index) => found = index,
            None => return Reply::text(404),
        }
    }
    // Checked before `open`, which would wait for a writer on a FIFO.
    if !found.is_file() {
        return Reply::text(404);
    }
    match File::open(&found).and_then(|f| Ok((f.metadata()?.len(), f))) {
        Ok((len, file)) => Reply {
            status: 200,
            content_type: content_type(&found),
            location: None,
            body: Body::File(file, len),
        },
        Err(_) => Reply::text(404),
    }
}

/// The served file or directory for a decoded URL path, canonicalized.
fn lookup(root: &Path, url_path: &str) -> Option<PathBuf> {
    let mut path = root.to_path_buf();
    for segment in url_path.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        // `..` and hidden names; `\` and `:` would let one segment hold a Windows path.
        if segment.starts_with('.') || segment.contains(['\\', ':', '\0']) {
            return None;
        }
        path.push(segment);
    }
    let canonical = path.canonicalize().ok()?;
    served_rel(root, &canonical)?;
    Some(canonical)
}

/// The URL path of `rel`, a path relative to the served root: `/` and the percent-encoded
/// segments. `None` when a segment is not UTF-8.
fn url_path(rel: &Path) -> Option<String> {
    let mut path = String::new();
    for part in rel.components() {
        path.push('/');
        percent_encode(part.as_os_str().to_str()?, &mut path);
    }
    if path.is_empty() {
        path.push('/');
    }
    Some(path)
}

/// `path` relative to `root` when the server may serve it: inside `root` and not hidden.
fn served_rel<'a>(root: &Path, path: &'a Path) -> Option<&'a Path> {
    let rel = path.strip_prefix(root).ok()?;
    rel.components()
        .all(|c| matches!(c, Component::Normal(name) if !name.to_string_lossy().starts_with('.')))
        .then_some(rel)
}

fn is_loopback_host(host: &str) -> bool {
    let (loopback, port) = match host.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((name, port)) => (name == "::1", port),
            None => return false,
        },
        None => {
            let (name, port) = host.find(':').map_or((host, ""), |i| host.split_at(i));
            (
                name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1",
                port,
            )
        }
    };
    loopback
        && (port.is_empty()
            || port
                .strip_prefix(':')
                .is_some_and(|p| p.parse::<u16>().is_ok()))
}

fn send(w: &mut impl Write, reply: Reply, head_only: bool, keep_alive: bool) -> io::Result<()> {
    let len = match &reply.body {
        Body::Text(text) => text.len() as u64,
        Body::File(_, len) => *len,
    };
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {len}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\nConnection: {}\r\n",
        reply.status,
        reason(reply.status),
        reply.content_type,
        if keep_alive { "keep-alive" } else { "close" },
    );
    if let Some(location) = &reply.location {
        let _ = write!(head, "Location: {location}\r\n");
    }
    if reply.status == 405 {
        head.push_str("Allow: GET, HEAD\r\n");
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes())?;
    if !head_only {
        match reply.body {
            Body::Text(text) => w.write_all(text.as_bytes())?,
            Body::File(file, len) => {
                // A file that shrank meanwhile would leave the client waiting for the rest.
                if io::copy(&mut file.take(len), w)? != len {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
        }
    }
    w.flush()
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        301 => "Moved Permanently",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "",
    }
}

fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "xhtml" => "application/xhtml+xml; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "webmanifest" => "application/manifest+json; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "txt" | "md" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            if !hex.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn percent_encode(segment: &str, out: &mut String) {
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn site(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("glcode-web-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("site/assets")).unwrap();
        fs::create_dir_all(dir.join("site/docs")).unwrap();
        fs::create_dir_all(dir.join("site/.git")).unwrap();
        fs::write(dir.join("site/index.html"), "<h1>home</h1>").unwrap();
        fs::write(dir.join("site/assets/app.js"), "export const x = 1;").unwrap();
        fs::write(dir.join("site/docs/index.html"), "docs").unwrap();
        fs::write(dir.join("site/my page.html"), "space").unwrap();
        fs::write(dir.join("site/.env"), "SECRET=1").unwrap();
        fs::write(dir.join("site/.git/config"), "[core]").unwrap();
        fs::write(dir.join("outside.txt"), "outside").unwrap();
        dir
    }

    /// Sends raw request bytes and returns the whole response; the server closes the
    /// connection because every request here says `Connection: close` or is refused.
    fn exchange(server: &StaticServer, raw: &str) -> String {
        let mut stream = TcpStream::connect(server.addr()).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    fn get(server: &StaticServer, path: &str) -> String {
        exchange(
            server,
            &format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"),
        )
    }

    fn status(response: &str) -> &str {
        response.split(' ').nth(1).unwrap_or_default()
    }

    #[test]
    fn serves_files_index_pages_and_root_relative_urls() {
        let dir = site("serve");
        let server = StaticServer::start(&dir.join("site"), 0).unwrap();

        let home = get(&server, "/");
        assert_eq!(status(&home), "200", "{home}");
        assert!(home.contains("Content-Type: text/html; charset=utf-8\r\n"));
        assert!(home.contains("Cache-Control: no-store\r\n"));
        assert!(home.contains("Cross-Origin-Resource-Policy: same-origin\r\n"));
        assert!(home.ends_with("\r\n\r\n<h1>home</h1>"));
        assert!(!home.contains("Access-Control"));

        let js = get(&server, "/assets/app.js?v=3");
        assert_eq!(status(&js), "200");
        assert!(js.contains("Content-Type: text/javascript; charset=utf-8\r\n"));
        assert!(js.contains("Content-Length: 19\r\n"));

        assert!(get(&server, "/my%20page.html").ends_with("space"));
        assert!(get(&server, "/docs/").ends_with("docs"));
        let redirect = get(&server, "/docs?tab=1");
        assert_eq!(status(&redirect), "301");
        assert!(redirect.contains("Location: /docs/?tab=1\r\n"));
        // Not `//docs/`, which a browser would take for the host `docs`.
        assert!(get(&server, "//docs").contains("Location: /docs/\r\n"));

        let head = exchange(
            &server,
            "HEAD /index.html HTTP/1.1\r\nHost: localhost:1\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(status(&head), "200");
        assert!(head.contains("Content-Length: 13\r\n") && head.ends_with("\r\n\r\n"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_hidden_files_escapes_foreign_hosts_and_other_methods() {
        let dir = site("refuse");
        let server = StaticServer::start(&dir.join("site"), 0).unwrap();

        for path in [
            "/.env",
            "/.git/config",
            "/%2eenv",
            "/../outside.txt",
            "/%2e%2e/outside.txt",
            "/assets/..%2f..%2foutside.txt",
            "/missing.html",
        ] {
            assert_eq!(status(&get(&server, path)), "404", "{path}");
        }
        assert_eq!(status(&get(&server, "/%zz")), "400");
        assert_eq!(status(&get(&server, "http://127.0.0.1/index.html")), "400");

        // DNS rebinding: a page on evil.example resolved to 127.0.0.1 sends its own host.
        let rebinding = exchange(
            &server,
            "GET /index.html HTTP/1.1\r\nHost: evil.example:8080\r\n\r\n",
        );
        assert_eq!(status(&rebinding), "403");
        let no_host = exchange(&server, "GET /index.html HTTP/1.0\r\n\r\n");
        assert_eq!(status(&no_host), "403");
        let two_hosts = exchange(
            &server,
            "GET /index.html HTTP/1.1\r\nHost: 127.0.0.1\r\nHost: evil.example\r\n\r\n",
        );
        assert_eq!(status(&two_hosts), "400");

        let post = exchange(
            &server,
            "POST /index.html HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n",
        );
        assert_eq!(status(&post), "405");
        assert!(post.contains("Allow: GET, HEAD\r\n"));

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("outside.txt"), dir.join("site/link.txt")).unwrap();
            assert_eq!(status(&get(&server, "/link.txt")), "404");
            // A FIFO would block `open` until a writer comes.
            let fifo = dir.join("site/pipe.html");
            if std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .is_ok_and(|s| s.success())
            {
                assert_eq!(status(&get(&server, "/pipe.html")), "404");
            }
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keeps_connections_alive_and_stops_on_drop() {
        let dir = site("alive");
        let server = StaticServer::start(&dir.join("site"), 0).unwrap();
        let addr = server.addr();

        let mut stream = TcpStream::connect(addr).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        for _ in 0..2 {
            stream
                .write_all(b"GET /assets/app.js HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .unwrap();
            let mut len = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(v) = line.strip_prefix("Content-Length: ") {
                    len = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            assert_eq!(body, b"export const x = 1;");
        }

        drop(server);
        assert!(TcpStream::connect(addr).is_err(), "the port is released");
        // The kept-alive connection serves nothing more from the stopped server.
        stream
            .write_all(b"GET /assets/app.js HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();
        let mut rest = Vec::new();
        assert_eq!(reader.read_to_end(&mut rest).unwrap_or(0), 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn falls_back_to_a_free_port_and_builds_urls() {
        let dir = site("urls");
        let first = StaticServer::start(&dir.join("site"), 0).unwrap();
        let taken = first.addr().port();
        let second = StaticServer::start(&dir.join("site"), taken).unwrap();
        assert_ne!(second.addr().port(), taken);

        let base = format!("http://{}", first.addr());
        let site_dir = dir.join("site");
        assert_eq!(first.url_for(&site_dir), Some(format!("{base}/")));
        assert_eq!(
            first.url_for(&site_dir.join("my page.html")),
            Some(format!("{base}/my%20page.html"))
        );
        assert_eq!(
            first.url_for(&site_dir.join("assets/app.js")),
            Some(format!("{base}/assets/app.js"))
        );
        assert_eq!(first.url_for(&site_dir.join(".env")), None);
        assert_eq!(first.url_for(&dir.join("outside.txt")), None);
        assert_eq!(first.url_for(&site_dir.join("missing.html")), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn document_root_stays_inside_the_project() {
        let dir = site("docroot");
        let project = dir.join("site");
        let canonical = project.canonicalize().unwrap();
        assert_eq!(document_root(&project, "").unwrap(), canonical);
        assert_eq!(
            document_root(&project, " assets ").unwrap(),
            canonical.join("assets")
        );
        for bad in ["..", "../site/../..", "missing", "index.html", "/"] {
            assert!(document_root(&project, bad).is_err(), "{bad}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn previewable_files_and_host_names() {
        assert!(is_previewable(Path::new("a/index.HTML")));
        assert!(is_previewable(Path::new("logo.svg")));
        assert!(!is_previewable(Path::new("main.go")));
        assert!(!is_previewable(Path::new("html")));

        for host in [
            "127.0.0.1",
            "127.0.0.1:63380",
            "localhost",
            "LOCALHOST:1",
            "[::1]",
            "[::1]:80",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "evil.example",
            "127.0.0.1.evil.example",
            "localhost.evil:80",
            "",
            "[::2]",
            "[::1].evil.example",
            "[::1]foo",
            "localhost:foo",
            "[localhost]",
            "[::1",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }
}
