//! Built-in `.http` client: parser, `{{var}}` environment substitution, cURL import/export,
//! live HTTP/1.1 TCP executor, and response history.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpRequestSpec {
    pub name: Option<String>,
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<String>,
    pub line: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpResponse {
    pub status_code: u16,
    pub status_text: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
    pub elapsed_ms: u64,
}

/// Parses `.http` files with `###` request separators, headers, body, and `{{var}}` interpolation.
pub fn parse_http_file(content: &str, env: &BTreeMap<String, String>) -> Vec<HttpRequestSpec> {
    let mut requests = Vec::new();
    let mut current_name: Option<String> = None;
    let mut method = String::new();
    let mut url = String::new();
    let mut headers = BTreeMap::new();
    let mut body_lines: Vec<String> = Vec::new();
    let mut in_body = false;
    let mut start_line = 1u32;

    let flush = |requests: &mut Vec<HttpRequestSpec>,
                 name: &mut Option<String>,
                 method: &mut String,
                 url: &mut String,
                 headers: &mut BTreeMap<String, String>,
                 body_lines: &mut Vec<String>,
                 start_line: u32| {
        if !method.is_empty() && !url.is_empty() {
            let body_joined = body_lines.join("\n").trim().to_string();
            requests.push(HttpRequestSpec {
                name: name.take(),
                method: std::mem::take(method),
                url: std::mem::take(url),
                headers: std::mem::take(headers),
                body: if body_joined.is_empty() {
                    None
                } else {
                    Some(body_joined)
                },
                line: start_line,
            });
        }
        body_lines.clear();
    };

    for (idx, raw) in content.lines().enumerate() {
        let line_no = idx as u32 + 1;
        let line = substitute_vars(raw, env);
        let trimmed = line.trim();

        if trimmed.starts_with("###") {
            flush(
                &mut requests,
                &mut current_name,
                &mut method,
                &mut url,
                &mut headers,
                &mut body_lines,
                start_line,
            );
            in_body = false;
            let title = trimmed.trim_start_matches('#').trim();
            current_name = if title.is_empty() {
                None
            } else {
                Some(title.to_string())
            };
            continue;
        }
        if method.is_empty() {
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
                continue;
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() >= 2 {
                method = parts[0].to_ascii_uppercase();
                url = parts[1].to_string();
                start_line = line_no;
            }
            continue;
        }
        if !in_body {
            if trimmed.is_empty() {
                in_body = true;
            } else if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_string(), v.trim().to_string());
            }
        } else {
            body_lines.push(line);
        }
    }
    flush(
        &mut requests,
        &mut current_name,
        &mut method,
        &mut url,
        &mut headers,
        &mut body_lines,
        start_line,
    );
    requests
}

pub fn substitute_vars(input: &str, env: &BTreeMap<String, String>) -> String {
    let mut out = input.to_string();
    for (k, v) in env {
        out = out.replace(&format!("{{{{{k}}}}}"), v);
    }
    out
}

/// Exports an `HttpRequestSpec` into an equivalent `curl` command line.
pub fn export_curl(req: &HttpRequestSpec) -> String {
    let mut parts = vec![format!("curl -X {} '{}'", req.method, req.url)];
    for (k, v) in &req.headers {
        parts.push(format!("-H '{k}: {v}'"));
    }
    if let Some(ref b) = req.body {
        parts.push(format!("-d '{}'", b.replace('\'', "'\\''")));
    }
    parts.join(" ")
}

/// Imports a `curl` command line into an `HttpRequestSpec`.
pub fn import_curl(cmd: &str) -> Result<HttpRequestSpec, String> {
    let tokens = shlex::split(cmd).ok_or("failed to tokenize curl command")?;
    let mut method = None;
    let mut url = None;
    let mut headers = BTreeMap::new();
    let mut body = None;
    let mut i = 0;
    while i < tokens.len() {
        match tokens[i].as_str() {
            "curl" => i += 1,
            "-X" | "--request" if i + 1 < tokens.len() => {
                method = Some(tokens[i + 1].to_ascii_uppercase());
                i += 2;
            }
            "-H" | "--header" if i + 1 < tokens.len() => {
                if let Some((k, v)) = tokens[i + 1].split_once(':') {
                    headers.insert(k.trim().to_string(), v.trim().to_string());
                }
                i += 2;
            }
            "-d" | "--data" | "--data-raw" if i + 1 < tokens.len() => {
                body = Some(tokens[i + 1].clone());
                i += 2;
            }
            tok if tok.starts_with("http://") || tok.starts_with("https://") => {
                url = Some(tok.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }
    let url = url.ok_or("no URL found in curl command")?;
    let method = method.unwrap_or_else(|| {
        if body.is_some() {
            "POST".into()
        } else {
            "GET".into()
        }
    });
    Ok(HttpRequestSpec {
        name: Some("Imported from cURL".into()),
        method,
        url,
        headers,
        body,
        line: 1,
    })
}

/// Executes an HTTP/1.1 request over plain TCP (`http://host[:port]/path`) for local dev APIs.
pub fn execute_http_plain(
    req: &HttpRequestSpec,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    let rest = req
        .url
        .strip_prefix("http://")
        .ok_or("plain TCP executor supports http:// URLs")?;
    let (host_port, path) = match rest.split_once('/') {
        Some((hp, p)) => (hp, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:80")
    };

    let t0 = Instant::now();
    let mut stream = TcpStream::connect(&addr).map_err(|e| format!("connect {addr}: {e}"))?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();

    let mut wire = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        req.method, path, host_port
    );
    for (k, v) in &req.headers {
        wire.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(ref b) = req.body {
        wire.push_str(&format!("Content-Length: {}\r\n\r\n{}", b.len(), b));
    } else {
        wire.push_str("\r\n");
    }
    stream
        .write_all(wire.as_bytes())
        .map_err(|e| e.to_string())?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("HTTP/1.1 000 Unknown");
    let mut sp = status_line.splitn(3, ' ');
    let _proto = sp.next();
    let status_code = sp.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let status_text = sp.next().unwrap_or("").to_string();
    let mut headers = BTreeMap::new();
    for h in lines {
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_string(), v.trim().to_string());
        }
    }

    Ok(HttpResponse {
        status_code,
        status_text,
        headers,
        body: body.to_string(),
        elapsed_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_file_roundtrips_curl_and_executes_against_loopback() {
        let mut env = BTreeMap::new();
        env.insert("base".into(), "http://127.0.0.1:8080".into());
        let src = "### List Users\nGET {{base}}/users\nAccept: application/json\n\n### Create\nPOST {{base}}/users\nContent-Type: application/json\n\n{\"name\":\"alice\"}\n";
        let reqs = parse_http_file(src, &env);
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].url, "http://127.0.0.1:8080/users");
        assert_eq!(reqs[1].body.as_deref(), Some("{\"name\":\"alice\"}"));

        let curl = export_curl(&reqs[1]);
        let parsed = import_curl(&curl).unwrap();
        assert_eq!(parsed.method, "POST");
        assert_eq!(parsed.url, reqs[1].url);
        assert_eq!(parsed.body, reqs[1].body);

        // Live loopback HTTP test.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 512];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\npong");
            }
        });
        let resp = execute_http_plain(
            &HttpRequestSpec {
                name: None,
                method: "GET".into(),
                url: format!("http://127.0.0.1:{port}/ping"),
                headers: BTreeMap::new(),
                body: None,
                line: 1,
            },
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(resp.status_code, 200);
        assert_eq!(resp.body, "pong");
        let _ = handle.join();
    }
}
