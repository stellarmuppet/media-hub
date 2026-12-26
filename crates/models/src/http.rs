//! Minimal blocking HTTP/1.1 client for local Loom endpoints.
//!
//! Loom is expected on loopback TCP (`http://127.0.0.1:PORT`) or a Unix
//! socket (`unix:/path`). The client deliberately implements only what the
//! model plane needs: fixed-length and chunked request/response bodies,
//! streaming reads for SSE and PCM, and no TLS/proxy layer.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("invalid endpoint: {0}")]
    InvalidEndpoint(String),
    #[error("connection failed: {0}")]
    Connect(String),
    #[error("HTTP I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("HTTP protocol error: {0}")]
    Protocol(String),
    #[error("HTTP status {code}: {body}")]
    Status { code: u16, body: String },
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    Http {
        host: String,
        port: u16,
        base: String,
    },
    Unix {
        path: PathBuf,
        base: String,
    },
}

impl Endpoint {
    pub fn parse(raw: &str) -> Result<Self, HttpError> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(HttpError::InvalidEndpoint("empty endpoint".into()));
        }
        if let Some(path) = raw.strip_prefix("unix:") {
            if path.is_empty() {
                return Err(HttpError::InvalidEndpoint(format!(
                    "missing socket path: {raw}"
                )));
            }
            return Ok(Self::Unix {
                path: PathBuf::from(path),
                base: String::new(),
            });
        }
        if raw.starts_with('/') {
            return Ok(Self::Unix {
                path: PathBuf::from(raw),
                base: String::new(),
            });
        }
        if let Some(rest) = raw.strip_prefix("http://") {
            let (authority, base) = match rest.find('/') {
                Some(index) => (
                    &rest[..index],
                    rest[index..].trim_end_matches('/').to_owned(),
                ),
                None => (rest, String::new()),
            };
            if authority.is_empty() {
                return Err(HttpError::InvalidEndpoint(format!("missing host: {raw}")));
            }
            let (host, port) = if let Some((host, port)) = authority.rsplit_once(':') {
                let port = port.parse::<u16>().map_err(|_| {
                    HttpError::InvalidEndpoint(format!("invalid port in endpoint: {raw}"))
                })?;
                (host.to_owned(), port)
            } else {
                (authority.to_owned(), 80)
            };
            if host.is_empty() {
                return Err(HttpError::InvalidEndpoint(format!("missing host: {raw}")));
            }
            return Ok(Self::Http { host, port, base });
        }
        Err(HttpError::InvalidEndpoint(format!(
            "unsupported endpoint scheme: {raw} (use http://host:port or unix:/path)"
        )))
    }

    pub fn display(&self) -> String {
        match self {
            Self::Http { host, port, base } => format!("http://{host}:{port}{base}"),
            Self::Unix { path, base } => {
                if base.is_empty() {
                    format!("unix:{}", path.display())
                } else {
                    format!("unix:{}{}", path.display(), base)
                }
            }
        }
    }

    fn path_for(&self, path: &str) -> String {
        let base = match self {
            Self::Http { base, .. } | Self::Unix { base, .. } => base.as_str(),
        };
        if path.starts_with('/') {
            format!("{base}{path}")
        } else {
            format!("{base}/{path}")
        }
    }

    fn host_header(&self) -> String {
        match self {
            Self::Http { host, port, .. } => format!("{host}:{port}"),
            Self::Unix { .. } => "localhost".to_owned(),
        }
    }

    fn connect(&self, timeout: Duration) -> Result<Box<dyn Conn>, HttpError> {
        match self {
            Self::Http { host, port, .. } => {
                let addrs = (host.as_str(), *port)
                    .to_socket_addrs()
                    .map_err(|err| HttpError::Connect(format!("resolve {host}:{port}: {err}")))?;
                let mut last = None;
                for addr in addrs {
                    match TcpStream::connect_timeout(&addr, timeout) {
                        Ok(stream) => {
                            let _ = stream.set_read_timeout(Some(timeout));
                            let _ = stream.set_write_timeout(Some(timeout));
                            let _ = stream.set_nodelay(true);
                            return Ok(Box::new(stream));
                        }
                        Err(err) => last = Some(err),
                    }
                }
                Err(HttpError::Connect(format!(
                    "{host}:{port}: {}",
                    last.map(|err| err.to_string())
                        .unwrap_or_else(|| "no addresses".to_owned())
                )))
            }
            Self::Unix { path, .. } => {
                let stream = UnixStream::connect(path)
                    .map_err(|err| HttpError::Connect(format!("unix:{}: {err}", path.display())))?;
                let _ = stream.set_read_timeout(Some(timeout));
                let _ = stream.set_write_timeout(Some(timeout));
                Ok(Box::new(stream))
            }
        }
    }
}

trait Conn: Read + Write + Send {}
impl<T: Read + Write + Send> Conn for T {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

enum BodyMode {
    Chunked { remaining: u64, done: bool },
    Sized(u64),
    UntilClose,
}

/// Streaming HTTP response body reader.
pub struct HttpStream {
    reader: BufReader<Box<dyn Conn>>,
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    mode: BodyMode,
}

impl Read for HttpStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match &mut self.mode {
            BodyMode::Sized(remaining) => {
                if *remaining == 0 {
                    return Ok(0);
                }
                let max = buf.len().min(*remaining as usize);
                let n = self.reader.read(&mut buf[..max])?;
                *remaining -= n as u64;
                Ok(n)
            }
            BodyMode::UntilClose => self.reader.read(buf),
            BodyMode::Chunked { remaining, done } => {
                if *done {
                    return Ok(0);
                }
                if *remaining == 0 {
                    let mut line = String::new();
                    let size = loop {
                        line.clear();
                        let n = self.reader.read_line(&mut line)?;
                        if n == 0 {
                            return Ok(0);
                        }
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            let hex = trimmed.split(';').next().unwrap_or("").trim();
                            break u64::from_str_radix(hex, 16).map_err(|_| {
                                std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    format!("invalid chunk size '{trimmed}'"),
                                )
                            })?;
                        }
                    };
                    if size == 0 {
                        loop {
                            line.clear();
                            let n = self.reader.read_line(&mut line)?;
                            if n == 0 || line.trim().is_empty() {
                                break;
                            }
                        }
                        *done = true;
                        return Ok(0);
                    }
                    *remaining = size;
                }
                let max = buf.len().min(*remaining as usize);
                let n = self.reader.read(&mut buf[..max])?;
                if n == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "truncated chunked response",
                    ));
                }
                *remaining -= n as u64;
                if *remaining == 0 {
                    let mut crlf = [0u8; 2];
                    if let Err(err) = self.reader.read_exact(&mut crlf) {
                        if err.kind() != std::io::ErrorKind::UnexpectedEof {
                            return Err(err);
                        }
                    }
                }
                Ok(n)
            }
        }
    }
}

impl HttpStream {
    /// Read one decoded body line (used for SSE). Returns `None` at EOF.
    pub fn read_body_line(&mut self) -> std::io::Result<Option<String>> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        Ok(Some(line))
    }

    pub fn read_all(&mut self) -> std::io::Result<Vec<u8>> {
        let mut out = Vec::new();
        self.read_to_end(&mut out)?;
        Ok(out)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

/// Open an HTTP request without buffering the response body.
pub fn open(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
    timeout: Duration,
) -> Result<HttpStream, HttpError> {
    let mut conn = endpoint.connect(timeout)?;
    let full_path = endpoint.path_for(path);
    let mut head = format!(
        "{method} {full_path} HTTP/1.1\r\nHost: {}\r\nAccept: */*\r\nContent-Length: {}\r\nConnection: close\r\n",
        endpoint.host_header(),
        body.len()
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    conn.write_all(head.as_bytes())?;
    if !body.is_empty() {
        conn.write_all(body)?;
    }
    conn.flush()?;
    let mut reader = BufReader::new(conn);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(HttpError::Protocol("empty HTTP response".into()));
    }
    let status = parse_status_line(line.trim())?;
    let mut response_headers = BTreeMap::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            response_headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let mode = if response_headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        BodyMode::Chunked {
            remaining: 0,
            done: false,
        }
    } else if let Some(length) = response_headers
        .get("content-length")
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        BodyMode::Sized(length)
    } else {
        BodyMode::UntilClose
    };
    Ok(HttpStream {
        reader,
        status,
        headers: response_headers,
        mode,
    })
}

fn parse_status_line(line: &str) -> Result<u16, HttpError> {
    let mut parts = line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(HttpError::Protocol(format!(
            "malformed HTTP status line: {line}"
        )));
    }
    parts
        .next()
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| HttpError::Protocol(format!("malformed HTTP status line: {line}")))
}

fn ensure_success(status: u16, body: &[u8]) -> Result<(), HttpError> {
    if (200..300).contains(&status) {
        Ok(())
    } else {
        let text = String::from_utf8_lossy(body);
        let clipped: String = text.chars().take(600).collect();
        Err(HttpError::Status {
            code: status,
            body: clipped,
        })
    }
}

/// Perform a request and buffer the complete response body.
pub fn request(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
    timeout: Duration,
) -> Result<HttpResponse, HttpError> {
    let mut stream = open(endpoint, method, path, headers, body, timeout)?;
    let response_body = stream.read_all()?;
    ensure_success(stream.status, &response_body)?;
    Ok(HttpResponse {
        status: stream.status,
        headers: stream.headers,
        body: response_body,
    })
}

pub fn get_json(
    endpoint: &Endpoint,
    path: &str,
    timeout: Duration,
) -> Result<serde_json::Value, HttpError> {
    let response = request(endpoint, "GET", path, &[], &[], timeout)?;
    Ok(serde_json::from_slice(&response.body)?)
}

pub fn post_json(
    endpoint: &Endpoint,
    path: &str,
    payload: &serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value, HttpError> {
    let body = serde_json::to_vec(payload)?;
    let response = request(
        endpoint,
        "POST",
        path,
        &[("Content-Type", "application/json".to_owned())],
        &body,
        timeout,
    )?;
    Ok(serde_json::from_slice(&response.body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    #[test]
    fn endpoint_parsing() {
        let http = Endpoint::parse("http://127.0.0.1:18084").unwrap();
        assert_eq!(
            http,
            Endpoint::Http {
                host: "127.0.0.1".into(),
                port: 18084,
                base: String::new()
            }
        );
        let unix = Endpoint::parse("unix:/tmp/loom.sock").unwrap();
        assert_eq!(
            unix,
            Endpoint::Unix {
                path: PathBuf::from("/tmp/loom.sock"),
                base: String::new()
            }
        );
        assert!(Endpoint::parse("https://example.com").is_err());
        assert!(Endpoint::parse("garbage").is_err());
    }

    fn spawn_once(response: &'static [u8]) -> (u16, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let text = String::from_utf8_lossy(&buf[..n]).to_string();
            stream.write_all(response).unwrap();
            stream.flush().unwrap();
            text
        });
        (port, handle)
    }

    #[test]
    fn parses_chunked_response_and_trailers() {
        let (port, handle) = spawn_once(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: audio/pcm\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\nLoom-Request-Metrics: x=1\r\n\r\n",
        );
        let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let response = request(
            &endpoint,
            "POST",
            "/v1/audio/speech",
            &[],
            b"{}",
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(response.body, b"hello world");
        assert_eq!(
            response.headers.get("content-type").map(String::as_str),
            Some("audio/pcm")
        );
        let request_text = handle.join().unwrap();
        assert!(
            request_text.starts_with("POST /v1/audio/speech HTTP/1.1\r\n"),
            "{request_text}"
        );
    }

    #[test]
    fn reports_non_success_status() {
        let (port, handle) =
            spawn_once(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 11\r\n\r\nbad request");
        let endpoint = Endpoint::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let err = request(
            &endpoint,
            "GET",
            "/v1/models",
            &[],
            &[],
            Duration::from_secs(2),
        )
        .unwrap_err();
        match err {
            HttpError::Status { code, body } => {
                assert_eq!(code, 400);
                assert!(body.contains("bad request"));
            }
            other => panic!("unexpected error: {other}"),
        }
        let _ = handle.join();
    }
}
