//! Local multimodal attachment store and upload parser (`sw-0jb.5`).
//!
//! Files are content-addressed by SHA-256 under
//! `<state_dir>/attachments/<id>/` (`original`, optional `thumbnail`,
//! `metadata.json`). Nothing is uploaded anywhere else: the HTTP endpoints
//! serve the stored bytes from the same hub origin for the SPA and future
//! agent/vision resolvers. No server-side transcoding in v0.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_THUMBNAIL_BYTES: usize = 1_048_576;
const MAX_FILENAME_CHARS: usize = 200;
const MAX_SOURCE_CHARS: usize = 64;
const MAX_PART_HEADER_BYTES: usize = 16 * 1024;

/// Metadata returned by `POST /api/attachments` and stored in
/// `<id>/metadata.json`. URLs are deterministic same-origin routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentInfo {
    pub id: String,
    /// `image`, `video`, or `audio`.
    pub kind: String,
    pub mime: String,
    pub size: u64,
    pub sha256: String,
    pub filename: String,
    /// Client-reported source (`web`, `camera`, `gallery`, ...).
    pub source: String,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ThumbnailUpload {
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// One validated upload ready for content-addressed storage.
#[derive(Debug, Clone)]
pub struct NewAttachment {
    pub bytes: Vec<u8>,
    pub filename: String,
    pub mime: String,
    pub source: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
    pub thumbnail: Option<ThumbnailUpload>,
}

/// Metadata + bytes + optional thumbnail for future agent/vision consumers.
#[derive(Debug, Clone)]
pub struct ResolvedAttachment {
    pub info: AttachmentInfo,
    pub bytes: Vec<u8>,
    pub thumbnail: Option<Vec<u8>>,
}

#[derive(Debug, thiserror::Error)]
pub enum AttachmentStoreError {
    #[error("attachment store I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("attachment metadata JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid attachment: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone)]
pub struct UploadError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl UploadError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

/// Parsed upload before store validation.
#[derive(Debug, Clone)]
pub struct ParsedUpload {
    pub bytes: Vec<u8>,
    pub filename: String,
    pub mime: String,
    pub source: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
    pub thumbnail: Option<ThumbnailUpload>,
}

/// Content-addressed local attachment store.
#[derive(Debug, Clone)]
pub struct AttachmentStore {
    root: PathBuf,
}

impl AttachmentStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn put(&self, input: NewAttachment) -> Result<AttachmentInfo, AttachmentStoreError> {
        if input.bytes.is_empty() {
            return Err(AttachmentStoreError::Invalid(
                "attachment file is empty".to_owned(),
            ));
        }
        let Some((kind, mime)) = classify_media(&input.mime, &input.filename) else {
            return Err(AttachmentStoreError::Invalid(format!(
                "unsupported attachment type '{}' for '{}'",
                input.mime, input.filename
            )));
        };
        if let Some(thumbnail) = &input.thumbnail {
            if thumbnail.bytes.is_empty() {
                return Err(AttachmentStoreError::Invalid(
                    "thumbnail is empty".to_owned(),
                ));
            }
            if thumbnail.bytes.len() > MAX_THUMBNAIL_BYTES {
                return Err(AttachmentStoreError::Invalid(format!(
                    "thumbnail exceeds {MAX_THUMBNAIL_BYTES} bytes"
                )));
            }
            if !matches!(
                normalized_mime(&thumbnail.mime).as_str(),
                "image/jpeg" | "image/png" | "image/webp"
            ) {
                return Err(AttachmentStoreError::Invalid(format!(
                    "unsupported thumbnail type '{}'",
                    thumbnail.mime
                )));
            }
        }
        let sha256 = sha256_hex(&input.bytes);
        let id = sha256.clone();
        let dir = self.root.join(&id);
        fs::create_dir_all(&dir)?;
        // Content-addressed: the original bytes are immutable for this id.
        let original_path = dir.join("original");
        if !original_path.exists() {
            write_atomic(&original_path, &input.bytes)?;
        }
        let thumbnail_path = dir.join("thumbnail");
        if let Some(thumbnail) = &input.thumbnail {
            write_atomic(&thumbnail_path, &thumbnail.bytes)?;
        }
        let has_thumbnail = thumbnail_path.exists();
        let created_at_ms = self
            .get_metadata(&id)
            .ok()
            .flatten()
            .map(|existing| existing.created_at_ms)
            .unwrap_or_else(now_unix_ms);
        let filename = sanitize_filename(&input.filename);
        let source = sanitize_source(&input.source);
        let info = AttachmentInfo {
            id: id.clone(),
            kind,
            mime,
            size: input.bytes.len() as u64,
            sha256,
            filename,
            source,
            created_at_ms,
            width: input.width,
            height: input.height,
            duration_ms: input.duration_ms,
            url: format!("/api/attachments/{id}"),
            thumbnail_url: has_thumbnail.then(|| format!("/api/attachments/{id}/thumbnail")),
        };
        let metadata_json = serde_json::to_vec_pretty(&info)?;
        write_atomic(&dir.join("metadata.json"), &metadata_json)?;
        Ok(info)
    }

    pub fn get_metadata(&self, id: &str) -> Result<Option<AttachmentInfo>, AttachmentStoreError> {
        if !valid_id(id) {
            return Ok(None);
        }
        let path = self.root.join(id).join("metadata.json");
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub fn read_bytes(&self, id: &str) -> Result<Option<Vec<u8>>, AttachmentStoreError> {
        if self.get_metadata(id)?.is_none() {
            return Ok(None);
        }
        match fs::read(self.root.join(id).join("original")) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub fn read_thumbnail(&self, id: &str) -> Result<Option<Vec<u8>>, AttachmentStoreError> {
        if self.get_metadata(id)?.is_none() {
            return Ok(None);
        }
        match fs::read(self.root.join(id).join("thumbnail")) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Resolve an attachment id to metadata + bytes (+ optional thumbnail) for
    /// future agent/vision model consumption.
    pub fn resolve(&self, id: &str) -> Result<Option<ResolvedAttachment>, AttachmentStoreError> {
        let Some(info) = self.get_metadata(id)? else {
            return Ok(None);
        };
        let Some(bytes) = self.read_bytes(id)? else {
            return Ok(None);
        };
        let thumbnail = self.read_thumbnail(id)?;
        Ok(Some(ResolvedAttachment {
            info,
            bytes,
            thumbnail,
        }))
    }

    pub fn list(&self) -> Result<Vec<AttachmentInfo>, AttachmentStoreError> {
        let mut items = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(items),
            Err(err) => return Err(err.into()),
        };
        for entry in entries.flatten() {
            let id = entry.file_name().to_string_lossy().to_string();
            if !valid_id(&id) {
                continue;
            }
            if let Some(info) = self.get_metadata(&id)? {
                items.push(info);
            }
        }
        items.sort_by_key(|item| item.created_at_ms);
        Ok(items)
    }

    /// Purge attachments older than `retention_days` (local-only default:
    /// `None` keeps everything). Returns the number of removed attachments.
    pub fn purge_expired(
        &self,
        retention_days: Option<u64>,
        now_ms: u64,
    ) -> Result<usize, AttachmentStoreError> {
        let Some(days) = retention_days else {
            return Ok(0);
        };
        let cutoff = now_ms.saturating_sub(days.saturating_mul(86_400_000));
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err.into()),
        };
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().to_string();
            if !valid_id(&id) {
                continue;
            }
            let Ok(Some(info)) = self.get_metadata(&id) else {
                continue;
            };
            if info.created_at_ms < cutoff {
                fs::remove_dir_all(&path)?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), now_unix_ms()));
    fs::write(&tmp, bytes)?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_FILENAME_CHARS)
        .collect();
    if cleaned.is_empty() {
        "attachment".to_owned()
    } else {
        cleaned
    }
}

fn sanitize_source(source: &str) -> String {
    let cleaned: String = source
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_SOURCE_CHARS)
        .collect();
    if cleaned.is_empty() {
        "web".to_owned()
    } else {
        cleaned
    }
}

fn normalized_mime(raw: &str) -> String {
    raw.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Allow-list mapping from (declared MIME, filename) to `(kind, canonical
/// MIME)`. Falls back to the filename extension when the MIME is empty or
/// octet-stream (some browsers report m4a/heic as empty).
pub fn classify_media(mime: &str, filename: &str) -> Option<(String, String)> {
    let mime = normalized_mime(mime);
    let direct = match mime.as_str() {
        "image/jpeg" | "image/jpg" => Some(("image", "image/jpeg")),
        "image/png" => Some(("image", "image/png")),
        "image/webp" => Some(("image", "image/webp")),
        "image/heic" => Some(("image", "image/heic")),
        "image/heif" => Some(("image", "image/heif")),
        "video/mp4" => Some(("video", "video/mp4")),
        "video/webm" => Some(("video", "video/webm")),
        "video/quicktime" => Some(("video", "video/quicktime")),
        "audio/wav" | "audio/x-wav" | "audio/wave" => Some(("audio", "audio/wav")),
        "audio/mpeg" | "audio/mp3" => Some(("audio", "audio/mpeg")),
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => Some(("audio", "audio/mp4")),
        "audio/ogg" => Some(("audio", "audio/ogg")),
        "audio/opus" => Some(("audio", "audio/opus")),
        "audio/webm" => Some(("audio", "audio/webm")),
        _ => None,
    };
    if let Some((kind, canonical)) = direct {
        return Some((kind.to_owned(), canonical.to_owned()));
    }
    if !mime.is_empty() && mime != "application/octet-stream" {
        return None;
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let inferred = match ext.as_str() {
        "jpg" | "jpeg" => Some(("image", "image/jpeg")),
        "png" => Some(("image", "image/png")),
        "webp" => Some(("image", "image/webp")),
        "heic" => Some(("image", "image/heic")),
        "heif" => Some(("image", "image/heif")),
        "mp4" => Some(("video", "video/mp4")),
        "webm" => Some(("video", "video/webm")),
        "mov" => Some(("video", "video/quicktime")),
        "wav" => Some(("audio", "audio/wav")),
        "mp3" => Some(("audio", "audio/mpeg")),
        "m4a" => Some(("audio", "audio/mp4")),
        "ogg" => Some(("audio", "audio/ogg")),
        "opus" => Some(("audio", "audio/opus")),
        _ => None,
    };
    inferred.map(|(kind, mime)| (kind.to_owned(), mime.to_owned()))
}

/// Parse a raw or multipart upload body. The HTTP layer has already read the
/// body under a bounded `Content-Length`.
pub fn parse_upload(
    content_type: &str,
    filename_header: Option<&str>,
    body: &[u8],
    max_attachment_bytes: u64,
    max_thumbnail_bytes: usize,
) -> Result<ParsedUpload, UploadError> {
    if content_type
        .trim()
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        parse_multipart(
            content_type,
            body,
            max_attachment_bytes,
            max_thumbnail_bytes,
        )
    } else {
        parse_raw(content_type, filename_header, body, max_attachment_bytes)
    }
}

fn parse_raw(
    content_type: &str,
    filename_header: Option<&str>,
    body: &[u8],
    max_attachment_bytes: u64,
) -> Result<ParsedUpload, UploadError> {
    if body.is_empty() {
        return Err(UploadError::new(
            400,
            "empty_file",
            "uploaded file is empty",
        ));
    }
    if body.len() as u64 > max_attachment_bytes {
        return Err(UploadError::new(
            413,
            "too_large",
            format!("attachment exceeds the {max_attachment_bytes}-byte limit"),
        ));
    }
    let filename = filename_header
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("attachment")
        .to_owned();
    Ok(ParsedUpload {
        bytes: body.to_vec(),
        filename,
        mime: content_type.trim().to_owned(),
        source: None,
        width: None,
        height: None,
        duration_ms: None,
        thumbnail: None,
    })
}

struct MultipartPart {
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn parse_multipart(
    content_type: &str,
    body: &[u8],
    max_attachment_bytes: u64,
    max_thumbnail_bytes: usize,
) -> Result<ParsedUpload, UploadError> {
    let boundary = boundary_from_content_type(content_type).ok_or_else(|| {
        UploadError::new(
            400,
            "invalid_content_type",
            "multipart/form-data is missing a boundary parameter",
        )
    })?;
    if boundary.is_empty() || boundary.len() > 128 {
        return Err(UploadError::new(
            400,
            "invalid_content_type",
            "invalid multipart boundary",
        ));
    }
    let delimiter = format!("--{boundary}");
    let delimiter = delimiter.as_bytes();
    let next_marker = format!("\r\n--{boundary}");
    let next_marker = next_marker.as_bytes();
    let mut pos = if body.starts_with(delimiter) {
        delimiter.len()
    } else {
        match find_subslice(body, delimiter) {
            Some(index) => index + delimiter.len(),
            None => {
                return Err(UploadError::new(
                    400,
                    "bad_multipart",
                    "multipart boundary not found in body",
                ))
            }
        }
    };
    let mut file: Option<(Vec<u8>, String, String)> = None;
    let mut thumbnail: Option<ThumbnailUpload> = None;
    let mut text_fields: BTreeMap<String, String> = BTreeMap::new();
    let mut parts = 0usize;
    loop {
        if body[pos..].starts_with(b"--") {
            break;
        }
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        } else if body[pos..].starts_with(b"\n") {
            pos += 1;
        } else {
            return Err(UploadError::new(
                400,
                "bad_multipart",
                "malformed multipart delimiter",
            ));
        }
        let Some(rel_end) = find_subslice(&body[pos..], next_marker) else {
            return Err(UploadError::new(
                400,
                "bad_multipart",
                "unterminated multipart part",
            ));
        };
        let part_bytes = &body[pos..pos + rel_end];
        let part = parse_part(part_bytes)?;
        parts += 1;
        if parts > 32 {
            return Err(UploadError::new(
                400,
                "too_many_parts",
                "multipart upload has too many parts",
            ));
        }
        let disposition = part
            .headers
            .get("content-disposition")
            .cloned()
            .unwrap_or_default();
        let name = parameter_value(&disposition, "name").unwrap_or_default();
        let filename = parameter_value(&disposition, "filename");
        if let Some(filename) = filename {
            let part_mime = part
                .headers
                .get("content-type")
                .cloned()
                .unwrap_or_else(|| "application/octet-stream".to_owned());
            if name == "file" {
                if part.body.is_empty() {
                    return Err(UploadError::new(
                        400,
                        "empty_file",
                        "uploaded file is empty",
                    ));
                }
                if part.body.len() as u64 > max_attachment_bytes {
                    return Err(UploadError::new(
                        413,
                        "too_large",
                        format!("attachment exceeds the {max_attachment_bytes}-byte limit"),
                    ));
                }
                file = Some((part.body, filename, part_mime));
            } else if name == "thumbnail" {
                if part.body.len() > max_thumbnail_bytes {
                    return Err(UploadError::new(
                        413,
                        "thumbnail_too_large",
                        format!("thumbnail exceeds {max_thumbnail_bytes} bytes"),
                    ));
                }
                if !matches!(
                    normalized_mime(&part_mime).as_str(),
                    "image/jpeg" | "image/png" | "image/webp"
                ) {
                    return Err(UploadError::new(
                        415,
                        "unsupported_thumbnail_type",
                        format!("unsupported thumbnail MIME type '{part_mime}'"),
                    ));
                }
                thumbnail = Some(ThumbnailUpload {
                    bytes: part.body,
                    mime: part_mime,
                });
            }
        } else if name == "source" || name == "width" || name == "height" || name == "duration_ms" {
            let value = String::from_utf8_lossy(&part.body).trim().to_owned();
            text_fields.insert(name, value);
        }
        pos += rel_end + next_marker.len();
    }
    let Some((bytes, filename, mime)) = file else {
        return Err(UploadError::new(
            400,
            "missing_file",
            "multipart upload must include a file part named 'file'",
        ));
    };
    Ok(ParsedUpload {
        bytes,
        filename,
        mime,
        source: text_fields.get("source").cloned(),
        width: parse_u32_field(text_fields.get("width"), "width")?,
        height: parse_u32_field(text_fields.get("height"), "height")?,
        duration_ms: parse_u64_field(text_fields.get("duration_ms"), "duration_ms")?,
        thumbnail,
    })
}

fn parse_part(bytes: &[u8]) -> Result<MultipartPart, UploadError> {
    let Some(head_end) = find_subslice(bytes, b"\r\n\r\n") else {
        return Err(UploadError::new(
            400,
            "bad_multipart",
            "multipart part is missing headers",
        ));
    };
    if head_end > MAX_PART_HEADER_BYTES {
        return Err(UploadError::new(
            400,
            "bad_multipart",
            "multipart part headers are too large",
        ));
    }
    let head = String::from_utf8_lossy(&bytes[..head_end]);
    let mut headers = BTreeMap::new();
    for line in head.split("\r\n") {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    Ok(MultipartPart {
        headers,
        body: bytes[head_end + 4..].to_vec(),
    })
}

fn boundary_from_content_type(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let (name, value) = part.split_once('=')?;
        if name.trim().eq_ignore_ascii_case("boundary") {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .unwrap_or(value);
            return Some(value.to_owned());
        }
    }
    None
}

fn parameter_value(header: &str, key: &str) -> Option<String> {
    let marker = format!("{key}=");
    let lower = header.to_ascii_lowercase();
    let index = lower.find(&marker)?;
    let rest = &header[index + marker.len()..];
    if let Some(rest) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut escaped = false;
        for ch in rest.chars() {
            if escaped {
                out.push(ch);
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                return Some(out);
            } else {
                out.push(ch);
            }
        }
        Some(out)
    } else {
        let value = rest.split(';').next().unwrap_or("").trim();
        Some(value.to_owned())
    }
}

fn parse_u32_field(value: Option<&String>, name: &str) -> Result<Option<u32>, UploadError> {
    match value.map(|v| v.trim()).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(raw) => raw.parse::<u32>().map(Some).map_err(|_| {
            UploadError::new(
                400,
                "invalid_metadata",
                format!("{name} must be a non-negative integer"),
            )
        }),
    }
}

fn parse_u64_field(value: Option<&String>, name: &str) -> Result<Option<u64>, UploadError> {
    match value.map(|v| v.trim()).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(raw) => raw.parse::<u64>().map(Some).map_err(|_| {
            UploadError::new(
                400,
                "invalid_metadata",
                format!("{name} must be a non-negative integer"),
            )
        }),
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_allowed_media_and_extensions() {
        assert_eq!(
            classify_media("image/jpeg; charset=binary", "x.jpg"),
            Some(("image".into(), "image/jpeg".into()))
        );
        assert_eq!(
            classify_media("audio/x-wav", "x.wav"),
            Some(("audio".into(), "audio/wav".into()))
        );
        assert_eq!(
            classify_media("", "clip.m4a"),
            Some(("audio".into(), "audio/mp4".into()))
        );
        assert_eq!(
            classify_media("application/octet-stream", "clip.webm"),
            Some(("video".into(), "video/webm".into()))
        );
        assert_eq!(classify_media("image/svg+xml", "x.svg"), None);
        assert_eq!(classify_media("application/pdf", "x.pdf"), None);
        assert_eq!(classify_media("", "unknown.bin"), None);
    }

    #[test]
    fn sha256_and_id_validation() {
        let hash = sha256_hex(b"abc");
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(valid_id(&hash));
        assert!(!valid_id("../etc/passwd"));
        assert!(!valid_id(&hash.to_uppercase()));
    }

    #[test]
    fn multipart_parse_with_thumbnail_and_fields() {
        let boundary = "----testboundary";
        let mut body = Vec::new();
        body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"pic.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n").as_bytes());
        body.extend_from_slice(b"JPEGDATA");
        body.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"thumbnail\"; filename=\"thumb.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n").as_bytes());
        body.extend_from_slice(b"THUMB");
        body.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"width\"\r\n\r\n320\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"source\"\r\n\r\ncamera\r\n--{boundary}--\r\n").as_bytes());
        let parsed = parse_multipart(
            &format!("multipart/form-data; boundary={boundary}"),
            &body,
            1024,
            1024,
        )
        .unwrap();
        assert_eq!(parsed.bytes, b"JPEGDATA");
        assert_eq!(parsed.filename, "pic.jpg");
        assert_eq!(parsed.mime, "image/jpeg");
        assert_eq!(parsed.source.as_deref(), Some("camera"));
        assert_eq!(parsed.width, Some(320));
        assert_eq!(parsed.height, None);
        assert_eq!(parsed.thumbnail.as_ref().unwrap().bytes, b"THUMB");
    }

    #[test]
    fn store_put_resolve_dedup_metadata_and_purge() {
        let tmp = tempfile::tempdir().unwrap();
        let store = AttachmentStore::new(tmp.path().join("attachments"));
        let input = NewAttachment {
            bytes: b"hello attachment".to_vec(),
            filename: "../nested/pic.png".to_owned(),
            mime: "image/png".to_owned(),
            source: "camera".to_owned(),
            width: Some(640),
            height: Some(480),
            duration_ms: None,
            thumbnail: Some(ThumbnailUpload {
                bytes: b"thumb".to_vec(),
                mime: "image/jpeg".to_owned(),
            }),
        };
        let info = store.put(input.clone()).unwrap();
        assert_eq!(info.kind, "image");
        assert_eq!(info.mime, "image/png");
        assert_eq!(info.filename, "pic.png");
        assert_eq!(info.source, "camera");
        assert_eq!(info.size, 16);
        assert_eq!(info.sha256, sha256_hex(b"hello attachment"));
        assert_eq!(info.id, info.sha256);
        assert_eq!(info.url, format!("/api/attachments/{}", info.id));
        assert_eq!(
            info.thumbnail_url.as_deref(),
            Some(format!("/api/attachments/{}/thumbnail", info.id).as_str())
        );
        assert_eq!(info.width, Some(640));
        assert_eq!(info.height, Some(480));
        assert!(store.root().join(&info.id).join("metadata.json").exists());
        assert!(store.root().join(&info.id).join("original").exists());
        assert!(store.root().join(&info.id).join("thumbnail").exists());
        let resolved = store.resolve(&info.id).unwrap().unwrap();
        assert_eq!(resolved.bytes, b"hello attachment");
        assert_eq!(resolved.thumbnail.unwrap(), b"thumb");
        assert_eq!(resolved.info, info);

        // Content-addressed dedup: same bytes -> same id, one list entry.
        let again = store.put(input).unwrap();
        assert_eq!(again.id, info.id);
        assert_eq!(store.list().unwrap().len(), 1);

        // Path traversal / malformed ids do not touch the filesystem.
        assert!(store.resolve("../../etc/passwd").unwrap().is_none());
        assert!(store.resolve(&info.id.to_uppercase()).unwrap().is_none());

        // Unsupported media types are rejected.
        let err = store
            .put(NewAttachment {
                bytes: b"<svg/>".to_vec(),
                filename: "x.svg".to_owned(),
                mime: "image/svg+xml".to_owned(),
                source: "web".to_owned(),
                width: None,
                height: None,
                duration_ms: None,
                thumbnail: None,
            })
            .unwrap_err();
        assert!(matches!(err, AttachmentStoreError::Invalid(_)));

        // Retention: None keeps everything; Some(days) purges old metadata.
        assert_eq!(store.purge_expired(None, now_unix_ms()).unwrap(), 0);
        let mut metadata = store.get_metadata(&info.id).unwrap().unwrap();
        metadata.created_at_ms = 1;
        fs::write(
            store.root().join(&info.id).join("metadata.json"),
            serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();
        assert_eq!(store.purge_expired(Some(1), 2 * 86_400_000).unwrap(), 1);
        assert!(store.get_metadata(&info.id).unwrap().is_none());
        assert!(!store.root().join(&info.id).exists());
        assert_eq!(store.list().unwrap().len(), 0);
    }

    #[test]
    fn multipart_rejects_oversize_and_missing_file() {
        let boundary = "b";
        let mut body = Vec::new();
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\nContent-Type: image/png\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(&[7u8; 2048]);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let err =
            parse_multipart("multipart/form-data; boundary=b", &body, 1024, 1024).unwrap_err();
        assert_eq!(err.status, 413);
        assert_eq!(err.code, "too_large");

        let body = format!("--{boundary}--\r\n");
        let err = parse_multipart(
            "multipart/form-data; boundary=b",
            body.as_bytes(),
            1024,
            1024,
        )
        .unwrap_err();
        assert_eq!(err.code, "missing_file");
    }
}
