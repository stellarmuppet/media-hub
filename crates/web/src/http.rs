//! Minimal HTTP/1.1 responder for the web surface: static embedded assets,
//! `/healthz`, the reserved `/api/attachments` stub, and `/ws` upgrade.
//! No framework: one request per connection with `Connection: close`.

use crate::assets;
use crate::session;
use crate::WebRuntime;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::watch;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const CSP: &str = "default-src 'self'; connect-src 'self' ws: wss:; img-src 'self' data: blob:; media-src 'self' blob: data:; script-src 'self'; style-src 'self'; worker-src 'self'; base-uri 'none'; frame-ancestors 'none'";

#[derive(Debug, Clone)]
pub(crate) struct RequestHead {
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
}

/// Replays already-read request bytes before delegating to the socket so the
/// WebSocket handshake parser can consume the original HTTP upgrade request.
pub(crate) struct PrefixedStream {
    prefix: Vec<u8>,
    pos: usize,
    inner: TcpStream,
}

impl PrefixedStream {
    pub(crate) fn new(prefix: Vec<u8>, inner: TcpStream) -> Self {
        Self {
            prefix,
            pos: 0,
            inner,
        }
    }
}

impl AsyncRead for PrefixedStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.pos < this.prefix.len() {
            let available = &this.prefix[this.pos..];
            let take = available.len().min(buf.remaining());
            buf.put_slice(&available[..take]);
            this.pos += take;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PrefixedStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

async fn read_request_head(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        let read = tokio::time::timeout(HEADER_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request header timeout"))??;
        if read == 0 {
            if buffer.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "connection closed before request",
                ));
            }
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if find_subslice(&buffer, b"\r\n\r\n").is_some() {
            return Ok(buffer);
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request headers too large",
            ));
        }
    }
    Ok(buffer)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_request_head(buffer: &[u8]) -> io::Result<RequestHead> {
    let end = find_subslice(buffer, b"\r\n\r\n").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete HTTP request headers",
        )
    })?;
    let text = std::str::from_utf8(&buffer[..end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 request headers"))?;
    let mut lines = text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?
        .to_ascii_uppercase();
    let target = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request target"))?
        .to_owned();
    let version = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing HTTP version"))?;
    if !version.starts_with("HTTP/1.") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported HTTP version {version}"),
        ));
    }
    let path = target.split(['?', '#']).next().unwrap_or("").to_owned();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let _ = target;
    Ok(RequestHead {
        method,
        path,
        headers,
    })
}

fn is_websocket_upgrade(request: &RequestHead) -> bool {
    let upgrade = request
        .headers
        .get("upgrade")
        .is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    let connection = request.headers.get("connection").is_some_and(|value| {
        value
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
    });
    upgrade && connection
}

pub(crate) async fn handle_connection(
    mut stream: TcpStream,
    runtime: Arc<WebRuntime>,
    shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let buffer = read_request_head(&mut stream).await?;
    let request = parse_request_head(&buffer)?;

    if request.path == "/ws" {
        if request.method != "GET" {
            return write_json(
                &mut stream,
                405,
                &json!({"error": "method_not_allowed", "message": "WebSocket requires GET"}),
                "no-store",
                false,
            )
            .await;
        }
        if !is_websocket_upgrade(&request) {
            return write_json(
                &mut stream,
                426,
                &json!({"error": "upgrade_required", "message": "/ws requires a WebSocket upgrade"}),
                "no-store",
                false,
            )
            .await;
        }
        let prefixed = PrefixedStream::new(buffer, stream);
        return session::handle_websocket(prefixed, runtime, shutdown).await;
    }

    handle_http(&mut stream, &request, &runtime).await
}

async fn handle_http(
    stream: &mut TcpStream,
    request: &RequestHead,
    runtime: &WebRuntime,
) -> io::Result<()> {
    let head_only = request.method == "HEAD";
    let is_get = request.method == "GET" || head_only;
    match (request.method.as_str(), request.path.as_str()) {
        ("GET" | "HEAD", "/healthz") => {
            let body = json!({
                "ok": true,
                "service": "media-hub",
                "version": media_hub_hub_version(),
                "protocol": media_hub_protocol::SURFACE_PROTOCOL,
                "surface_id": runtime.config.surface_id,
            });
            write_json(stream, 200, &body, "no-store", head_only).await
        }
        ("POST", "/api/attachments") => {
            write_json(
                stream,
                501,
                &json!({
                    "error": "not_implemented",
                    "message": "attachment uploads arrive in the multimodal attachment step (sw-0jb.5)"
                }),
                "no-store",
                false,
            )
            .await
        }
        ("GET" | "HEAD", "/api/attachments") => {
            write_json(
                stream,
                405,
                &json!({
                    "error": "method_not_allowed",
                    "message": "POST multipart uploads arrive in sw-0jb.5"
                }),
                "no-store",
                head_only,
            )
            .await
        }
        ("GET" | "HEAD", "/favicon.ico") => {
            write_response(
                stream,
                204,
                "image/x-icon",
                b"",
                "public, max-age=3600",
                head_only,
            )
            .await
        }
        (_, path) if is_get => {
            if let Some(asset) = assets::lookup(path) {
                write_response(
                    stream,
                    200,
                    asset.content_type,
                    asset.bytes,
                    asset.cache_control,
                    head_only,
                )
                .await
            } else {
                write_json(
                    stream,
                    404,
                    &json!({"error": "not_found", "message": format!("no route for {path}")}),
                    "no-store",
                    head_only,
                )
                .await
            }
        }
        (_, path) => {
            write_json(
                stream,
                405,
                &json!({"error": "method_not_allowed", "message": format!("{path} does not allow {}", request.method)}),
                "no-store",
                false,
            )
            .await
        }
    }
}

fn media_hub_hub_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        404 => "Not Found",
        405 => "Method Not Allowed",
        426 => "Upgrade Required",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "OK",
    }
}

async fn write_json(
    stream: &mut TcpStream,
    status: u16,
    value: &Value,
    cache_control: &str,
    head_only: bool,
) -> io::Result<()> {
    let body =
        serde_json::to_vec(value).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    write_response(
        stream,
        status,
        "application/json; charset=utf-8",
        &body,
        cache_control,
        head_only,
    )
    .await
}

async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    cache_control: &str,
    head_only: bool,
) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: {cache_control}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: {CSP}\r\n\r\n",
        status_reason(status),
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    if !head_only && !body.is_empty() {
        stream.write_all(body).await?;
    }
    stream.flush().await?;
    Ok(())
}
