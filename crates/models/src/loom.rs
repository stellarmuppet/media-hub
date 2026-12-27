//! Loom HTTP profile clients (OpenAI-shaped text/speech/recognition APIs).

use crate::http::{self, Endpoint, HttpError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(120);
pub const DEFAULT_SPEECH_TIMEOUT: Duration = Duration::from_secs(300);
pub const DEFAULT_CHAT_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, thiserror::Error)]
pub enum LoomError {
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unexpected response from Loom: {0}")]
    Unexpected(String),
}

#[derive(Debug, Clone)]
pub struct LoomClient {
    endpoint: Endpoint,
}

impl LoomClient {
    pub fn new(endpoint: &str) -> Result<Self, LoomError> {
        Ok(Self {
            endpoint: Endpoint::parse(endpoint)?,
        })
    }

    pub fn endpoint(&self) -> String {
        self.endpoint.display()
    }

    pub fn endpoint_ref(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn get_value(&self, path: &str) -> Result<Value, LoomError> {
        Ok(http::get_json(
            &self.endpoint,
            path,
            DEFAULT_CONTROL_TIMEOUT,
        )?)
    }

    pub fn status_value(&self) -> Result<Value, LoomError> {
        self.get_value("/v1/status")
    }

    pub fn models_value(&self) -> Result<Value, LoomError> {
        self.get_value("/v1/models")
    }

    /// Fetch `/v1/status` + `/v1/models` and summarise readiness.
    pub fn health(&self) -> LoomHealth {
        let endpoint = self.endpoint.display();
        let mut health = LoomHealth {
            endpoint: endpoint.clone(),
            reachable: false,
            registration_ready: false,
            models: Vec::new(),
            error: None,
        };
        let status = match self.status_value() {
            Ok(value) => value,
            Err(err) => {
                health.error = Some(err.to_string());
                return health;
            }
        };
        health.reachable = true;
        let catalog = self.models_value().unwrap_or(Value::Null);
        let catalog_entries: Vec<&Value> = catalog
            .get("data")
            .and_then(Value::as_array)
            .map(|items| items.iter().collect())
            .unwrap_or_default();
        let status_entries: Vec<&Value> = status
            .get("data")
            .and_then(Value::as_array)
            .map(|items| items.iter().collect())
            .unwrap_or_default();
        let mut seen = Vec::new();
        for entry in status_entries.iter().chain(catalog_entries.iter()) {
            let id = entry
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            if id.is_empty() || seen.contains(&id) {
                continue;
            }
            seen.push(id.clone());
            let loom = entry.get("loom");
            let kind = loom
                .and_then(|l| l.get("kind"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let registration = loom
                .and_then(|l| l.get("registration"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let parameter_phase = loom
                .and_then(|l| l.get("parameters"))
                .and_then(Value::as_object)
                .and_then(|params| {
                    params
                        .values()
                        .find_map(|p| p.get("phase").and_then(Value::as_str).map(str::to_owned))
                });
            let service_endpoint = loom
                .and_then(|l| l.get("endpoint"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            health.models.push(LoomModelInfo {
                id,
                kind,
                registration,
                parameter_phase,
                endpoint: service_endpoint,
            });
        }
        if health.models.is_empty() {
            health.error = Some("server reports no models".to_owned());
        } else if health
            .models
            .iter()
            .all(|m| m.registration.as_deref() == Some("ready"))
        {
            health.registration_ready = true;
        } else {
            let states: Vec<String> = health
                .models
                .iter()
                .map(|m| {
                    format!(
                        "{}={}",
                        m.id,
                        m.registration.as_deref().unwrap_or("unknown")
                    )
                })
                .collect();
            health.error = Some(format!("not ready: {}", states.join(", ")));
        }
        health
    }

    /// Upload a WAV utterance for finite full-context transcription.
    pub fn transcribe_wav(
        &self,
        wav: &[u8],
        filename: &str,
        model: &str,
        language: Option<&str>,
        prompt: Option<&str>,
    ) -> Result<Transcription, LoomError> {
        let mut fields = vec![
            MultipartField::text("model", model),
            MultipartField::text("response_format", "json"),
        ];
        if let Some(language) = language.filter(|s| !s.trim().is_empty()) {
            fields.push(MultipartField::text("language", language));
        }
        if let Some(prompt) = prompt.filter(|s| !s.trim().is_empty()) {
            fields.push(MultipartField::text("prompt", prompt));
        }
        let (body, content_type) = multipart_body(&fields, "file", filename, wav, "audio/wav");
        let started = Instant::now();
        let response = http::request(
            &self.endpoint,
            "POST",
            "/v1/audio/transcriptions",
            &[("Content-Type", content_type)],
            &body,
            DEFAULT_TRANSCRIBE_TIMEOUT,
        )?;
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        let value: Value = serde_json::from_slice(&response.body)?;
        let text = extract_transcript(&value)
            .ok_or_else(|| LoomError::Unexpected(format!("transcription has no text: {value}")))?;
        Ok(Transcription {
            text,
            elapsed_ms,
            raw: value,
        })
    }

    pub fn transcribe_file(
        &self,
        path: &std::path::Path,
        model: &str,
        language: Option<&str>,
        prompt: Option<&str>,
    ) -> Result<Transcription, LoomError> {
        let bytes = std::fs::read(path).map_err(HttpError::Io)?;
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("utterance.wav")
            .to_owned();
        self.transcribe_wav(&bytes, &filename, model, language, prompt)
    }

    /// Stream PCM16 audio from `/v1/audio/speech`, invoking `on_chunk` per
    /// decoded body chunk. Returns first-chunk and total wall times.
    pub fn speak_stream(
        &self,
        request: &SpeechRequest,
        on_chunk: &mut dyn FnMut(&[u8]),
    ) -> Result<SpeechStreamResult, LoomError> {
        self.speak_stream_until(request, &mut |chunk| {
            on_chunk(chunk);
            true
        })
    }

    /// Like [`Self::speak_stream`], but stops reading the response when
    /// `on_chunk` returns `false` (used for generation cancellation).
    pub fn speak_stream_until(
        &self,
        request: &SpeechRequest,
        on_chunk: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<SpeechStreamResult, LoomError> {
        let payload = request.payload();
        let body = serde_json::to_vec(&payload)?;
        let started = Instant::now();
        let mut stream = http::open(
            &self.endpoint,
            "POST",
            "/v1/audio/speech",
            &[("Content-Type", "application/json".to_owned())],
            &body,
            DEFAULT_SPEECH_TIMEOUT,
        )
        .map_err(LoomError::Http)?;
        if !(200..300).contains(&stream.status) {
            let body = stream.read_all().unwrap_or_default();
            let text: String = String::from_utf8_lossy(&body).chars().take(600).collect();
            return Err(LoomError::Http(HttpError::Status {
                code: stream.status,
                body: text,
            }));
        }
        let mut first_chunk_ms = None;
        let mut bytes = 0u64;
        let mut chunks = 0usize;
        let mut carry: Option<u8> = None;
        let mut buf = [0u8; 8192];
        loop {
            let n = std::io::Read::read(&mut stream, &mut buf).map_err(HttpError::Io)?;
            if n == 0 {
                break;
            }
            bytes += n as u64;
            // PCM16 chunks must stay sample-aligned: carry a trailing odd byte
            // into the next read rather than emitting a split sample.
            let mut aligned = Vec::with_capacity(n + 1);
            if let Some(prev) = carry.take() {
                aligned.push(prev);
            }
            aligned.extend_from_slice(&buf[..n]);
            if aligned.len() % 2 == 1 {
                carry = aligned.pop();
            }
            if !aligned.is_empty() {
                if first_chunk_ms.is_none() {
                    first_chunk_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                }
                chunks += 1;
                if !on_chunk(&aligned) {
                    break;
                }
            }
        }
        // A trailing odd byte cannot form a PCM16 sample; valid streams never
        // produce one, so drop it rather than emit a misaligned chunk.
        let _ = carry;
        let total_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(SpeechStreamResult {
            first_chunk_ms: first_chunk_ms.unwrap_or(total_ms),
            total_ms,
            bytes,
            chunks,
        })
    }

    /// Convenience: synthesize to a complete PCM16 byte buffer.
    pub fn speak_all(
        &self,
        request: &SpeechRequest,
    ) -> Result<(Vec<u8>, SpeechStreamResult), LoomError> {
        let mut pcm = Vec::new();
        let result = self.speak_stream(request, &mut |chunk| pcm.extend_from_slice(chunk))?;
        Ok((pcm, result))
    }

    /// POST an OpenAI-compatible chat completion with SSE streaming.
    pub fn chat_stream(
        &self,
        request: &ChatRequest,
        on_delta: &mut dyn FnMut(&str),
    ) -> Result<ChatResult, LoomError> {
        let mut payload = json!({
            "model": request.model,
            "messages": request.messages,
            "stream": true,
        });
        if let Some(temperature) = request.temperature {
            payload["temperature"] = json!(temperature);
        }
        if let Some(max_tokens) = request.max_tokens {
            payload["max_tokens"] = json!(max_tokens);
        }
        let body = serde_json::to_vec(&payload)?;
        let started = Instant::now();
        let mut stream = http::open(
            &self.endpoint,
            "POST",
            "/v1/chat/completions",
            &[("Content-Type", "application/json".to_owned())],
            &body,
            DEFAULT_CHAT_TIMEOUT,
        )
        .map_err(LoomError::Http)?;
        if !(200..300).contains(&stream.status) {
            let body = stream.read_all().unwrap_or_default();
            let text: String = String::from_utf8_lossy(&body).chars().take(600).collect();
            return Err(LoomError::Http(HttpError::Status {
                code: stream.status,
                body: text,
            }));
        }
        let is_sse = stream
            .header("content-type")
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
        let mut text = String::new();
        let mut first_token_ms = None;
        let mut model = Some(request.model.clone());
        let mut usage = None;
        let mut timings = None;
        if is_sse {
            while let Some(line) = stream.read_body_line().map_err(HttpError::Io)? {
                let line = line.trim();
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data.is_empty() {
                    continue;
                }
                if data == "[DONE]" {
                    break;
                }
                let Ok(chunk) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                if let Some(id) = chunk.get("model").and_then(Value::as_str) {
                    model = Some(id.to_owned());
                }
                if let Some(u) = chunk.get("usage").filter(|u| !u.is_null()) {
                    usage = Some(u.clone());
                }
                if let Some(t) = chunk.get("timings").filter(|t| !t.is_null()) {
                    timings = Some(t.clone());
                }
                if let Some(content) = chunk
                    .get("choices")
                    .and_then(Value::as_array)
                    .and_then(|choices| choices.first())
                    .and_then(|choice| choice.get("delta"))
                    .and_then(extract_content)
                {
                    if !content.is_empty() {
                        if first_token_ms.is_none() {
                            first_token_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                        }
                        text.push_str(&content);
                        on_delta(&content);
                    }
                }
            }
        } else {
            let body = stream.read_all().map_err(HttpError::Io)?;
            let value: Value = serde_json::from_slice(&body)?;
            if let Some(id) = value.get("model").and_then(Value::as_str) {
                model = Some(id.to_owned());
            }
            usage = value.get("usage").filter(|u| !u.is_null()).cloned();
            timings = value.get("timings").filter(|t| !t.is_null()).cloned();
            if let Some(content) = value
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|choices| choices.first())
                .and_then(|choice| {
                    choice
                        .get("message")
                        .and_then(|m| m.get("content"))
                        .or_else(|| choice.get("delta").and_then(|d| d.get("content")))
                        .or_else(|| choice.get("text"))
                })
                .and_then(extract_content)
            {
                if !content.is_empty() {
                    first_token_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                    text.push_str(&content);
                    on_delta(&content);
                }
            }
        }
        Ok(ChatResult {
            text,
            first_token_ms,
            total_ms: started.elapsed().as_secs_f64() * 1000.0,
            model,
            usage,
            timings,
        })
    }

    pub fn list_voices(&self) -> Result<Value, LoomError> {
        self.get_value("/v1/audio/voices")
    }

    pub fn register_voice(
        &self,
        id: &str,
        model: &str,
        wav: &[u8],
        filename: &str,
    ) -> Result<Value, LoomError> {
        let fields = vec![
            MultipartField::text("model", model),
            MultipartField::text("id", id),
        ];
        let (body, content_type) = multipart_body(&fields, "file", filename, wav, "audio/wav");
        let response = http::request(
            &self.endpoint,
            "POST",
            "/v1/audio/voices",
            &[("Content-Type", content_type)],
            &body,
            DEFAULT_CONTROL_TIMEOUT,
        )?;
        Ok(serde_json::from_slice(&response.body)?)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LoomModelInfo {
    pub id: String,
    pub kind: Option<String>,
    pub registration: Option<String>,
    pub parameter_phase: Option<String>,
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoomHealth {
    pub endpoint: String,
    pub reachable: bool,
    pub registration_ready: bool,
    pub models: Vec<LoomModelInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Transcription {
    pub text: String,
    pub elapsed_ms: f64,
    pub raw: Value,
}

#[derive(Debug, Clone)]
pub struct SpeechRequest {
    pub model: String,
    pub input: String,
    pub voice: Option<String>,
    pub instructions: Option<String>,
    pub seed: Option<u64>,
    pub speed: Option<f64>,
}

impl SpeechRequest {
    pub fn payload(&self) -> Value {
        let mut payload = json!({
            "model": self.model,
            "input": self.input,
            "response_format": "pcm",
        });
        if let Some(voice) = &self.voice {
            payload["voice"] = json!(voice);
        }
        if let Some(instructions) = &self.instructions {
            payload["instructions"] = json!(instructions);
        }
        if let Some(seed) = self.seed {
            payload["seed"] = json!(seed);
        }
        if let Some(speed) = self.speed {
            payload["speed"] = json!(speed);
        }
        payload
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpeechStreamResult {
    pub first_chunk_ms: f64,
    pub total_ms: f64,
    pub bytes: u64,
    pub chunks: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub temperature: Option<f64>,
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct ChatResult {
    pub text: String,
    pub first_token_ms: Option<f64>,
    pub total_ms: f64,
    pub model: Option<String>,
    pub usage: Option<Value>,
    pub timings: Option<Value>,
}

struct MultipartField {
    name: String,
    value: String,
}

impl MultipartField {
    fn text(name: &str, value: &str) -> Self {
        Self {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }
}

fn multipart_body(
    fields: &[MultipartField],
    file_name: &str,
    filename: &str,
    data: &[u8],
    content_type: &str,
) -> (Vec<u8>, String) {
    let boundary = "----media-hub-loom-boundary";
    let mut body = Vec::with_capacity(data.len() + 512);
    for field in fields {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!(
                "Content-Disposition: form-data; name=\"{}\"\r\n\r\n",
                field.name
            )
            .as_bytes(),
        );
        body.extend_from_slice(field.value.as_bytes());
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{file_name}\"; filename=\"{filename}\"\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(format!("Content-Type: {content_type}\r\n\r\n").as_bytes());
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (body, format!("multipart/form-data; boundary={boundary}"))
}

fn extract_transcript(value: &Value) -> Option<String> {
    if let Some(text) = value.get("text").and_then(Value::as_str) {
        return Some(text.to_owned());
    }
    if let Some(text) = value.get("transcription").and_then(Value::as_str) {
        return Some(text.to_owned());
    }
    value
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn extract_content(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return Some(text.to_owned());
    }
    if let Some(text) = value.get("content").and_then(Value::as_str) {
        return Some(text.to_owned());
    }
    if let Some(items) = value.get("content").and_then(Value::as_array) {
        let mut out = String::new();
        for item in items {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                out.push_str(text);
            }
        }
        if !out.is_empty() {
            return Some(out);
        }
    }
    value.get("text").and_then(Value::as_str).map(str::to_owned)
}
