//! Minimal HTTP/1.1 responder for the web surface: embedded static assets,
//! `/healthz`, attachment upload/download routes, and `/ws` upgrade.
//! No framework: one request per connection with `Connection: close`.

use crate::assets;
use crate::attachments::{self, AttachmentStoreError, UploadError};
use crate::session;
use crate::WebRuntime;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::watch;

const MAX_HEADER_BYTES: usize = 16 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30);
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
    let header_end = find_subslice(&buffer, b"\r\n\r\n")
        .map(|index| index + 4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "incomplete headers"))?;
    let leftover = buffer[header_end..].to_vec();
    let request = parse_request_head(&buffer[..header_end])?;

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

    handle_http(&mut stream, &request, &leftover, &runtime).await
}

enum AttachmentRoute<'a> {
    Collection,
    Original(&'a str),
    Metadata(&'a str),
    Thumbnail(&'a str),
}

fn attachment_route(path: &str) -> Option<AttachmentRoute<'_>> {
    if path == "/api/attachments" {
        return Some(AttachmentRoute::Collection);
    }
    let rest = path.strip_prefix("/api/attachments/")?;
    if let Some(id) = rest.strip_suffix("/metadata") {
        if !id.contains('/') && !id.is_empty() {
            return Some(AttachmentRoute::Metadata(id));
        }
    }
    if let Some(id) = rest.strip_suffix("/thumbnail") {
        if !id.contains('/') && !id.is_empty() {
            return Some(AttachmentRoute::Thumbnail(id));
        }
    }
    if !rest.is_empty() && !rest.contains('/') {
        return Some(AttachmentRoute::Original(rest));
    }
    None
}

async fn handle_http(
    stream: &mut TcpStream,
    request: &RequestHead,
    leftover: &[u8],
    runtime: &WebRuntime,
) -> io::Result<()> {
    let head_only = request.method == "HEAD";
    let is_get = request.method == "GET" || head_only;

    if let Some(route) = attachment_route(&request.path) {
        return match route {
            AttachmentRoute::Collection => {
                if request.method == "POST" {
                    handle_upload(stream, request, leftover, runtime).await
                } else {
                    write_json(
                        stream,
                        405,
                        &json!({
                            "error": "method_not_allowed",
                            "message": "POST multipart/raw uploads are accepted at /api/attachments"
                        }),
                        "no-store",
                        head_only,
                    )
                    .await
                }
            }
            other => {
                if is_get {
                    handle_attachment_get(stream, other, head_only, runtime).await
                } else {
                    write_json(
                        stream,
                        405,
                        &json!({
                            "error": "method_not_allowed",
                            "message": format!("{} does not allow {}", request.path, request.method)
                        }),
                        "no-store",
                        false,
                    )
                    .await
                }
            }
        };
    }

    match (request.method.as_str(), request.path.as_str()) {
        ("GET" | "HEAD", "/healthz") => {
            let body = json!({
                "ok": true,
                "service": "media-hub",
                "version": env!("CARGO_PKG_VERSION"),
                "protocol": media_hub_protocol::SURFACE_PROTOCOL,
                "surface_id": runtime.config.surface_id,
            });
            write_json(stream, 200, &body, "no-store", head_only).await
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

async fn read_upload_body(
    stream: &mut TcpStream,
    leftover: &[u8],
    length: usize,
) -> io::Result<Vec<u8>> {
    let mut body = Vec::with_capacity(length);
    let take = leftover.len().min(length);
    body.extend_from_slice(&leftover[..take]);
    if body.len() < length {
        let mut rest = vec![0u8; length - body.len()];
        tokio::time::timeout(UPLOAD_TIMEOUT, stream.read_exact(&mut rest))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "upload body timeout"))??;
        body.extend_from_slice(&rest);
    }
    Ok(body)
}

async fn write_upload_error(stream: &mut TcpStream, error: &UploadError) -> io::Result<()> {
    write_json(
        stream,
        error.status,
        &json!({"error": error.code, "message": error.message}),
        "no-store",
        false,
    )
    .await
}

async fn handle_upload(
    stream: &mut TcpStream,
    request: &RequestHead,
    leftover: &[u8],
    runtime: &WebRuntime,
) -> io::Result<()> {
    let Some(store) = &runtime.attachments else {
        return write_json(
            stream,
            501,
            &json!({
                "error": "attachments_not_configured",
                "message": "attachment store is not configured in this hub runtime"
            }),
            "no-store",
            false,
        )
        .await;
    };
    let Some(content_length) = request
        .headers
        .get("content-length")
        .and_then(|value| value.trim().parse::<u64>().ok())
    else {
        return write_json(
            stream,
            411,
            &json!({
                "error": "length_required",
                "message": "Content-Length is required for attachment uploads"
            }),
            "no-store",
            false,
        )
        .await;
    };
    let max_file_bytes = runtime.config.max_attachment_bytes;
    let max_wire_bytes = max_file_bytes
        .saturating_add(attachments::MAX_THUMBNAIL_BYTES as u64)
        .saturating_add(128 * 1024);
    if content_length > max_wire_bytes {
        return write_json(
            stream,
            413,
            &json!({
                "error": "too_large",
                "message": format!("attachment exceeds the {max_file_bytes}-byte limit"),
                "max_bytes": max_file_bytes
            }),
            "no-store",
            false,
        )
        .await;
    }
    let body = match read_upload_body(stream, leftover, content_length as usize).await {
        Ok(body) => body,
        Err(err) => {
            return write_json(
                stream,
                400,
                &json!({"error": "bad_upload", "message": format!("could not read upload body: {err}")}),
                "no-store",
                false,
            )
            .await;
        }
    };
    let content_type = request
        .headers
        .get("content-type")
        .map(String::as_str)
        .unwrap_or("");
    let filename_header = request.headers.get("x-filename").map(String::as_str);
    let parsed = match attachments::parse_upload(
        content_type,
        filename_header,
        &body,
        max_file_bytes,
        attachments::MAX_THUMBNAIL_BYTES,
    ) {
        Ok(parsed) => parsed,
        Err(err) => return write_upload_error(stream, &err).await,
    };
    if attachments::classify_media(&parsed.mime, &parsed.filename).is_none() {
        return write_json(
            stream,
            415,
            &json!({
                "error": "unsupported_media_type",
                "message": format!("unsupported attachment MIME type '{}'", parsed.mime)
            }),
            "no-store",
            false,
        )
        .await;
    }
    let _ = store.purge_expired(runtime.config.attachment_retention_days, now_unix_ms());
    let new_attachment = attachments::NewAttachment {
        bytes: parsed.bytes,
        filename: parsed.filename,
        mime: parsed.mime,
        source: parsed.source.unwrap_or_else(|| "web".to_owned()),
        width: parsed.width,
        height: parsed.height,
        duration_ms: parsed.duration_ms,
        thumbnail: parsed.thumbnail,
    };
    match store.put(new_attachment) {
        Ok(info) => {
            let value = serde_json::to_value(&info)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
            write_json(stream, 201, &value, "no-store", false).await
        }
        Err(AttachmentStoreError::Invalid(message)) => {
            let (status, code) = if message.contains("unsupported") {
                (415, "unsupported_media_type")
            } else {
                (400, "invalid_attachment")
            };
            write_json(
                stream,
                status,
                &json!({"error": code, "message": message}),
                "no-store",
                false,
            )
            .await
        }
        Err(err) => {
            tracing::warn!(%err, "attachment store error");
            write_json(
                stream,
                500,
                &json!({"error": "store_error", "message": "failed to store attachment"}),
                "no-store",
                false,
            )
            .await
        }
    }
}

async fn handle_attachment_get(
    stream: &mut TcpStream,
    route: AttachmentRoute<'_>,
    head_only: bool,
    runtime: &WebRuntime,
) -> io::Result<()> {
    let Some(store) = &runtime.attachments else {
        return write_json(
            stream,
            501,
            &json!({"error": "attachments_not_configured", "message": "attachment store is not configured"}),
            "no-store",
            head_only,
        )
        .await;
    };
    match route {
        AttachmentRoute::Original(id) => {
            let info = match store.get_metadata(id) {
                Ok(Some(info)) => info,
                Ok(None) => return attachment_not_found(stream, head_only).await,
                Err(err) => return store_error(stream, &err, head_only).await,
            };
            let Some(bytes) = (match store.read_bytes(id) {
                Ok(bytes) => bytes,
                Err(err) => return store_error(stream, &err, head_only).await,
            }) else {
                return attachment_not_found(stream, head_only).await;
            };
            write_response(
                stream,
                200,
                &info.mime,
                &bytes,
                "private, max-age=31536000, immutable",
                head_only,
            )
            .await
        }
        AttachmentRoute::Metadata(id) => match store.get_metadata(id) {
            Ok(Some(info)) => {
                let value = serde_json::to_value(&info)
                    .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
                write_json(stream, 200, &value, "no-store", head_only).await
            }
            Ok(None) => attachment_not_found(stream, head_only).await,
            Err(err) => store_error(stream, &err, head_only).await,
        },
        AttachmentRoute::Thumbnail(id) => {
            let exists = match store.get_metadata(id) {
                Ok(Some(_)) => true,
                Ok(None) => false,
                Err(err) => return store_error(stream, &err, head_only).await,
            };
            if !exists {
                return attachment_not_found(stream, head_only).await;
            }
            let Some(bytes) = (match store.read_thumbnail(id) {
                Ok(bytes) => bytes,
                Err(err) => return store_error(stream, &err, head_only).await,
            }) else {
                return attachment_not_found(stream, head_only).await;
            };
            write_response(
                stream,
                200,
                sniff_image_mime(&bytes),
                &bytes,
                "private, max-age=31536000, immutable",
                head_only,
            )
            .await
        }
        AttachmentRoute::Collection => unreachable!(),
    }
}

async fn attachment_not_found(stream: &mut TcpStream, head_only: bool) -> io::Result<()> {
    write_json(
        stream,
        404,
        &json!({"error": "not_found", "message": "attachment not found"}),
        "no-store",
        head_only,
    )
    .await
}

async fn store_error(
    stream: &mut TcpStream,
    err: &AttachmentStoreError,
    head_only: bool,
) -> io::Result<()> {
    tracing::warn!(%err, "attachment store read error");
    write_json(
        stream,
        500,
        &json!({"error": "store_error", "message": "failed to read attachment"}),
        "no-store",
        head_only,
    )
    .await
}

fn sniff_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        "image/png"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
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
