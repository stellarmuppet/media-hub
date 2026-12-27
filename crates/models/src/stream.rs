//! Candidate `loom.stream.v1` streaming recognition client, PCM resampling,
//! and deterministic Tap-to-Start turn policy.
//!
//! The wire client mirrors `sources/loom-serve-voice/docs/protocol.md`: one
//! WebSocket session per utterance, JSON control/event messages plus binary
//! 16-byte-header PCM16 audio frames, input credits, cumulative `events.ack`,
//! explicit `input.eof`, and `cancel`. The server emits typed transcript,
//! activity, and observation events; the policy here owns thresholds,
//! action delay, fallback timeout, hard cap, commit and cancel decisions.

use crate::roles::RoleRegistry;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

pub const STREAM_PROTOCOL: &str = "loom.stream.v1";
pub const DEFAULT_STREAM_PATH: &str = "/v1/stream";
pub const DEFAULT_INPUT_SAMPLE_RATE: u32 = 16_000;
pub const STREAM_AUDIO_HEADER_BYTES: usize = 16;
pub const STREAM_AUDIO_VERSION: u8 = 1;
pub const STREAM_AUDIO_KIND_INPUT: u8 = 1;
pub const STREAM_AUDIO_FORMAT_PCM16LE: u8 = 1;

static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("stream configuration error: {0}")]
    Config(String),
    #[error("stream I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("stream WebSocket error: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("stream JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("stream protocol error: {0}")]
    Protocol(String),
    #[error("stream flow control violation: {0}")]
    FlowControl(String),
    #[error("stream closed before completion")]
    Closed,
    #[error("stream server error {code}: {message}")]
    Server {
        code: String,
        message: String,
        retryable: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamClientConfig {
    /// WebSocket endpoint (`ws://host:port`, optional `/v1/stream`).
    pub endpoint: String,
    /// Model/deployment selector sent in `stream.open`.
    pub model: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub outputs: Option<Vec<String>>,
    #[serde(default = "default_input_sample_rate")]
    pub input_sample_rate: u32,
    #[serde(default = "default_input_channels")]
    pub input_channels: u16,
    #[serde(default = "default_input_format")]
    pub input_format: String,
}

fn default_input_sample_rate() -> u32 {
    DEFAULT_INPUT_SAMPLE_RATE
}

fn default_input_channels() -> u16 {
    1
}

fn default_input_format() -> String {
    "pcm16le".to_owned()
}

impl Default for StreamClientConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            model: String::new(),
            language: None,
            prompt: None,
            outputs: None,
            input_sample_rate: DEFAULT_INPUT_SAMPLE_RATE,
            input_channels: 1,
            input_format: default_input_format(),
        }
    }
}

impl StreamClientConfig {
    /// Build from a role binding (e.g. `asr_stream`). Streaming endpoints must
    /// be explicit `ws://` URLs; model options are language/prompt/outputs
    /// plus policy keys consumed by [`StreamPolicyConfig::from_options`].
    pub fn from_registry(registry: &RoleRegistry, role: &str) -> Result<Self, StreamError> {
        let binding = registry
            .binding(role)
            .ok_or_else(|| StreamError::Config(format!("no model role '{role}' configured")))?;
        let endpoint = binding
            .endpoint
            .clone()
            .or_else(|| registry.default_endpoint.clone())
            .ok_or_else(|| StreamError::Config(format!("role '{role}' has no endpoint")))?;
        if !endpoint.trim().starts_with("ws://") {
            return Err(StreamError::Config(format!(
                "role '{role}' endpoint must be a ws:// URL (got '{}')",
                endpoint
            )));
        }
        let language = binding
            .option_str("language")
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned);
        let prompt = binding
            .option_str("prompt")
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned);
        let outputs = match binding.options.get("outputs") {
            None => None,
            Some(Value::String(name)) => Some(vec![name.clone()]),
            Some(Value::Array(items)) => {
                let mut names = Vec::new();
                for item in items {
                    let Some(name) = item.as_str() else {
                        return Err(StreamError::Config(
                            "options.outputs entries must be strings".to_owned(),
                        ));
                    };
                    names.push(name.to_owned());
                }
                if names.is_empty() {
                    return Err(StreamError::Config(
                        "options.outputs must not be empty".to_owned(),
                    ));
                }
                Some(names)
            }
            Some(_) => {
                return Err(StreamError::Config(
                    "options.outputs must be a string or array of strings".to_owned(),
                ));
            }
        };
        let input_sample_rate = binding
            .option_u64("input_sample_rate")
            .map(|value| value as u32)
            .unwrap_or(DEFAULT_INPUT_SAMPLE_RATE);
        let input_channels = binding
            .option_u64("input_channels")
            .map(|value| value as u16)
            .unwrap_or(1);
        let input_format = binding
            .option_str("input_format")
            .unwrap_or("pcm16le")
            .to_owned();
        let config = Self {
            endpoint,
            model: binding.deployment.clone(),
            language,
            prompt,
            outputs,
            input_sample_rate,
            input_channels,
            input_format,
        };
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), StreamError> {
        if self.endpoint.trim().is_empty() {
            return Err(StreamError::Config("stream endpoint is empty".to_owned()));
        }
        if !self.endpoint.trim().starts_with("ws://") {
            return Err(StreamError::Config(format!(
                "stream endpoint must start with ws:// (got '{}')",
                self.endpoint
            )));
        }
        if self.model.trim().is_empty() {
            return Err(StreamError::Config("stream model is empty".to_owned()));
        }
        if self.input_sample_rate == 0 || self.input_channels == 0 {
            return Err(StreamError::Config(
                "stream input geometry must be positive".to_owned(),
            ));
        }
        if self.input_format != "pcm16le" {
            return Err(StreamError::Config(format!(
                "unsupported stream input format '{}' (v0 supports pcm16le)",
                self.input_format
            )));
        }
        Ok(())
    }

    pub fn ws_url(&self) -> Result<String, StreamError> {
        normalize_stream_url(&self.endpoint)
    }

    /// Minimal synchronous TCP reachability probe for doctor/status.
    pub fn probe_tcp(&self, timeout: Duration) -> Result<(), String> {
        use std::net::ToSocketAddrs;
        let url = self.ws_url().map_err(|err| err.to_string())?;
        let rest = url
            .strip_prefix("ws://")
            .ok_or_else(|| "stream endpoint must be ws://".to_owned())?;
        let authority = rest.split('/').next().unwrap_or(rest);
        let address = if authority.contains(':') {
            authority.to_owned()
        } else {
            format!("{authority}:80")
        };
        let addrs = address
            .to_socket_addrs()
            .map_err(|err| format!("cannot resolve {address}: {err}"))?;
        for addr in addrs {
            if std::net::TcpStream::connect_timeout(&addr, timeout).is_ok() {
                return Ok(());
            }
        }
        Err(format!("cannot connect to {url}"))
    }
}

pub fn normalize_stream_url(endpoint: &str) -> Result<String, StreamError> {
    let mut url = endpoint.trim().to_owned();
    if url.is_empty() {
        return Err(StreamError::Config("stream endpoint is empty".to_owned()));
    }
    if let Some(rest) = url.strip_prefix("http://") {
        url = format!("ws://{rest}");
    } else if let Some(rest) = url.strip_prefix("https://") {
        url = format!("wss://{rest}");
    } else if !url.starts_with("ws://") && !url.starts_with("wss://") {
        if url.contains("://") {
            return Err(StreamError::Config(format!(
                "unsupported stream endpoint scheme in '{url}'"
            )));
        }
        url = format!("ws://{url}");
    }
    if url.starts_with("wss://") {
        return Err(StreamError::Config(
            "wss:// is not supported by the local streaming client; use ws://".to_owned(),
        ));
    }
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| StreamError::Config("invalid stream endpoint".to_owned()))?;
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return Err(StreamError::Config(
            "stream endpoint host is empty".to_owned(),
        ));
    }
    let path = if path.is_empty() || path == "/" {
        DEFAULT_STREAM_PATH.to_owned()
    } else {
        path
    };
    Ok(format!("ws://{authority}{path}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamGeometry {
    pub sample_rate: u32,
    pub channels: u16,
    pub format: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamLimits {
    pub max_input_frames: u64,
    pub input_credit_frames: u64,
    pub max_unacked_events: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamOpened {
    pub protocol: String,
    pub stream_id: String,
    pub request_id: String,
    pub model: String,
    pub outputs: Vec<String>,
    pub stream_geometry: StreamGeometry,
    pub limits: StreamLimits,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamTranscriptEvent {
    pub seq: u64,
    pub segment_id: u64,
    pub revision: u64,
    #[serde(rename = "final")]
    pub final_segment: bool,
    pub text: String,
    #[serde(default)]
    pub begin_frame: Option<u64>,
    #[serde(default)]
    pub end_frame: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamActivityEvent {
    pub seq: u64,
    pub begin_frame: u64,
    pub end_frame: u64,
    pub speech_probability: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamObservationWindow {
    pub begin_frame: u64,
    pub end_frame: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamObservationEvent {
    pub seq: u64,
    pub name: String,
    pub value: f64,
    pub frame: u64,
    #[serde(default)]
    pub window: Option<StreamObservationWindow>,
    #[serde(default)]
    pub horizon_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamCompleted {
    #[serde(default)]
    pub stream_id: Option<String>,
    #[serde(default)]
    pub input_frames: Option<u64>,
    #[serde(default)]
    pub transcript: String,
    #[serde(default)]
    pub statistics: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamErrorEvent {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamServerMessage {
    InputCredit { frames: u64 },
    Transcript(StreamTranscriptEvent),
    Activity(StreamActivityEvent),
    Observation(StreamObservationEvent),
    Completed(StreamCompleted),
    Error(StreamErrorEvent),
    Cancelled { stream_id: Option<String> },
    Pong,
}

/// Encode one 16-byte little-endian `loom.stream.v1` binary audio header plus
/// its interleaved PCM16LE payload.
pub fn encode_stream_audio_frame(
    geometry: &StreamGeometry,
    start_frame: u64,
    pcm: &[u8],
) -> Result<Vec<u8>, StreamError> {
    let format = match geometry.format.as_str() {
        "pcm16le" => STREAM_AUDIO_FORMAT_PCM16LE,
        "f32le" => 2,
        other => {
            return Err(StreamError::Config(format!(
                "unsupported stream wire format '{other}'"
            )));
        }
    };
    let bytes_per_frame = geometry.channels as usize * if format == 1 { 2 } else { 4 };
    if bytes_per_frame == 0 || !pcm.len().is_multiple_of(bytes_per_frame) || pcm.is_empty() {
        return Err(StreamError::Protocol(
            "stream audio payload must be a nonempty frame-aligned buffer".to_owned(),
        ));
    }
    let mut frame = Vec::with_capacity(STREAM_AUDIO_HEADER_BYTES + pcm.len());
    frame.push(STREAM_AUDIO_VERSION);
    frame.push(STREAM_AUDIO_KIND_INPUT);
    frame.push(format);
    frame.push(geometry.channels as u8);
    frame.extend_from_slice(&geometry.sample_rate.to_le_bytes());
    frame.extend_from_slice(&start_frame.to_le_bytes());
    frame.extend_from_slice(pcm);
    Ok(frame)
}

pub struct StreamConnection {
    ws: WebSocketStream<TcpStream>,
    opened: StreamOpened,
    input_credit: u64,
}

impl StreamConnection {
    pub fn opened(&self) -> &StreamOpened {
        &self.opened
    }

    pub fn stream_id(&self) -> &str {
        &self.opened.stream_id
    }

    pub fn geometry(&self) -> &StreamGeometry {
        &self.opened.stream_geometry
    }

    pub fn limits(&self) -> StreamLimits {
        self.opened.limits
    }

    pub fn input_credit(&self) -> u64 {
        self.input_credit
    }

    /// Read the next server message, automatically handling WebSocket
    /// ping/close and updating tracked input credit.
    pub async fn next_message(&mut self) -> Result<Option<StreamServerMessage>, StreamError> {
        loop {
            let Some(message) = self.ws.next().await else {
                return Ok(None);
            };
            let message = message?;
            match message {
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(text.as_str())?;
                    let Some(kind) = value.get("type").and_then(Value::as_str) else {
                        return Err(StreamError::Protocol(
                            "server message is missing type".to_owned(),
                        ));
                    };
                    match kind {
                        "input.credit" => {
                            let frames =
                                value.get("frames").and_then(Value::as_u64).ok_or_else(|| {
                                    StreamError::Protocol("input.credit missing frames".to_owned())
                                })?;
                            self.input_credit = self.input_credit.saturating_add(frames);
                            return Ok(Some(StreamServerMessage::InputCredit { frames }));
                        }
                        "transcript" => {
                            return Ok(Some(StreamServerMessage::Transcript(
                                serde_json::from_value(value)?,
                            )));
                        }
                        "activity" => {
                            return Ok(Some(StreamServerMessage::Activity(
                                serde_json::from_value(value)?,
                            )));
                        }
                        "observation" => {
                            return Ok(Some(StreamServerMessage::Observation(
                                serde_json::from_value(value)?,
                            )));
                        }
                        "completed" => {
                            return Ok(Some(StreamServerMessage::Completed(
                                serde_json::from_value(value)?,
                            )));
                        }
                        "error" => {
                            let event: StreamErrorEvent = serde_json::from_value(value)?;
                            return Ok(Some(StreamServerMessage::Error(event)));
                        }
                        "cancelled" => {
                            let stream_id = value
                                .get("stream_id")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            return Ok(Some(StreamServerMessage::Cancelled { stream_id }));
                        }
                        "pong" => return Ok(Some(StreamServerMessage::Pong)),
                        "opened" => {
                            return Err(StreamError::Protocol(
                                "unexpected duplicate opened message".to_owned(),
                            ));
                        }
                        other => {
                            return Err(StreamError::Protocol(format!(
                                "unknown server message type '{other}'"
                            )));
                        }
                    }
                }
                Message::Ping(payload) => {
                    self.ws.send(Message::Pong(payload)).await?;
                }
                Message::Pong(_) => {}
                Message::Close(_) => return Ok(None),
                Message::Binary(_) | Message::Frame(_) => {}
            }
        }
    }

    /// Send one PCM16 audio frame. The caller must keep `start_frame`
    /// contiguous and the frame within currently available input credit.
    pub async fn send_audio(&mut self, start_frame: u64, pcm: &[u8]) -> Result<(), StreamError> {
        let bytes_per_frame = self.opened.stream_geometry.channels as u64 * 2;
        if bytes_per_frame == 0
            || pcm.is_empty()
            || !(pcm.len() as u64).is_multiple_of(bytes_per_frame)
        {
            return Err(StreamError::Protocol(
                "audio frame must be nonempty and frame-aligned".to_owned(),
            ));
        }
        let frames = pcm.len() as u64 / bytes_per_frame;
        if frames > self.input_credit {
            return Err(StreamError::FlowControl(format!(
                "audio frame of {frames} frames exceeds input credit {}",
                self.input_credit
            )));
        }
        let frame = encode_stream_audio_frame(&self.opened.stream_geometry, start_frame, pcm)?;
        self.ws.send(Message::Binary(frame.into())).await?;
        self.input_credit -= frames;
        Ok(())
    }

    pub async fn send_ack(&mut self, up_to_seq: u64) -> Result<(), StreamError> {
        let text = json!({"type": "events.ack", "up_to_seq": up_to_seq}).to_string();
        self.ws.send(Message::Text(text.into())).await?;
        Ok(())
    }

    pub async fn send_eof(&mut self) -> Result<(), StreamError> {
        self.ws
            .send(Message::Text(
                json!({"type": "input.eof"}).to_string().into(),
            ))
            .await?;
        Ok(())
    }

    pub async fn cancel(&mut self, reason: Option<&str>) -> Result<(), StreamError> {
        let mut message = json!({"type": "cancel"});
        if let Some(reason) = reason {
            message["reason"] = json!(reason);
        }
        self.ws
            .send(Message::Text(message.to_string().into()))
            .await?;
        Ok(())
    }

    pub async fn close(mut self) -> Result<(), StreamError> {
        let _ = self.ws.close(None).await;
        Ok(())
    }
}

impl StreamClientConfig {
    /// Open a WebSocket `/v1/stream` session and wait for the server's
    /// `opened` response.
    pub async fn connect(&self) -> Result<StreamConnection, StreamError> {
        self.validate()?;
        let url = self.ws_url()?;
        let rest = url
            .strip_prefix("ws://")
            .ok_or_else(|| StreamError::Config("stream endpoint must be ws://".to_owned()))?;
        let authority = rest.split('/').next().unwrap_or(rest);
        let tcp = TcpStream::connect(authority).await?;
        let _ = tcp.set_nodelay(true);
        let (mut ws, _) = tokio_tungstenite::client_async(url.as_str(), tcp).await?;
        let request_id = format!(
            "mh-{}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_micros())
                .unwrap_or(0),
            NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)
        );
        let mut open = json!({
            "type": "stream.open",
            "request_id": request_id,
            "model": self.model,
            "input": {
                "sample_rate": self.input_sample_rate,
                "channels": self.input_channels,
                "format": self.input_format,
            },
        });
        if let Some(language) = &self.language {
            open["language"] = json!(language);
        }
        if let Some(prompt) = &self.prompt {
            open["prompt"] = json!(prompt);
        }
        if let Some(outputs) = &self.outputs {
            open["outputs"] = json!(outputs);
        }
        ws.send(Message::Text(open.to_string().into())).await?;
        loop {
            let Some(message) = ws.next().await else {
                return Err(StreamError::Closed);
            };
            match message? {
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(text.as_str())?;
                    let kind = value.get("type").and_then(Value::as_str).unwrap_or("");
                    match kind {
                        "opened" => {
                            let opened: StreamOpened = serde_json::from_value(value)?;
                            if opened.protocol != STREAM_PROTOCOL {
                                return Err(StreamError::Protocol(format!(
                                    "unsupported stream protocol '{}'",
                                    opened.protocol
                                )));
                            }
                            return Ok(StreamConnection {
                                ws,
                                opened,
                                input_credit: 0,
                            });
                        }
                        "error" => {
                            let event: StreamErrorEvent = serde_json::from_value(value)?;
                            return Err(StreamError::Server {
                                code: event.code,
                                message: event.message,
                                retryable: event.retryable,
                            });
                        }
                        _ => {
                            return Err(StreamError::Protocol(format!(
                                "expected opened, got '{kind}'"
                            )));
                        }
                    }
                }
                Message::Ping(payload) => {
                    ws.send(Message::Pong(payload)).await?;
                }
                Message::Close(_) => return Err(StreamError::Closed),
                Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
            }
        }
    }
}

/// Stateful PCM16 mono resampler (e.g. surface 24 kHz → model 16 kHz).
pub struct Pcm16Resampler {
    resampler: media_hub_audio::resample::Resampler,
    carry_byte: Option<u8>,
}

impl Pcm16Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        Self {
            resampler: media_hub_audio::resample::Resampler::new(in_rate, out_rate, 1),
            carry_byte: None,
        }
    }

    pub fn out_rate(&self) -> u32 {
        self.resampler.out_rate()
    }

    pub fn process(&mut self, pcm: &[u8]) -> Vec<u8> {
        let mut samples = Vec::with_capacity(pcm.len() / 2 + 1);
        let mut bytes = Vec::with_capacity(pcm.len() + 1);
        if let Some(carry) = self.carry_byte.take() {
            bytes.push(carry);
        }
        bytes.extend_from_slice(pcm);
        let (chunks, remainder) = bytes.as_chunks::<2>();
        for chunk in chunks {
            samples.push(i16::from_le_bytes(*chunk) as f32 / 32768.0);
        }
        if remainder.len() == 1 {
            self.carry_byte = Some(remainder[0]);
        }
        let mut resampled = Vec::new();
        self.resampler.process(&samples, &mut resampled);
        f32_to_pcm16(&resampled)
    }

    pub fn finish(&mut self) -> Vec<u8> {
        let mut resampled = Vec::new();
        self.resampler.finish(&mut resampled);
        f32_to_pcm16(&resampled)
    }
}

fn f32_to_pcm16(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let value = (sample * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamPolicyConfig {
    /// `turn_complete` observation probability threshold.
    pub turn_complete_threshold: f64,
    /// Activity speech probability threshold.
    pub speech_threshold: f64,
    /// Minimum delay after a high `turn_complete` observation before commit.
    pub action_delay_ms: u64,
    /// Trailing-silence fallback timeout after speech activity. Zero disables.
    pub fallback_timeout_ms: u64,
    /// Hard listening-window cap (auto-commit).
    pub hard_max_ms: u64,
}

impl Default for StreamPolicyConfig {
    fn default() -> Self {
        Self {
            turn_complete_threshold: 0.8,
            speech_threshold: 0.5,
            action_delay_ms: 200,
            fallback_timeout_ms: 3_000,
            hard_max_ms: 30_000,
        }
    }
}

impl StreamPolicyConfig {
    /// Parse policy overrides from role `options`; non-policy keys
    /// (language/prompt/outputs/input geometry) are ignored.
    pub fn from_options(options: &BTreeMap<String, Value>) -> Result<Self, String> {
        let mut config = Self::default();
        if let Some(value) = options.get("turn_complete_threshold") {
            config.turn_complete_threshold = value
                .as_f64()
                .ok_or_else(|| "turn_complete_threshold must be a number".to_owned())?;
        }
        if let Some(value) = options.get("speech_threshold") {
            config.speech_threshold = value
                .as_f64()
                .ok_or_else(|| "speech_threshold must be a number".to_owned())?;
        }
        for (key, field) in [
            ("action_delay_ms", &mut config.action_delay_ms),
            ("fallback_timeout_ms", &mut config.fallback_timeout_ms),
            ("hard_max_ms", &mut config.hard_max_ms),
        ] {
            if let Some(value) = options.get(key) {
                let parsed = value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
                    .ok_or_else(|| format!("{key} must be a non-negative integer"))?;
                *field = parsed;
            }
        }
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.turn_complete_threshold.is_finite()
            || !(0.0..=1.0).contains(&self.turn_complete_threshold)
        {
            return Err("turn_complete_threshold must be within 0..=1".to_owned());
        }
        if !self.speech_threshold.is_finite() || !(0.0..=1.0).contains(&self.speech_threshold) {
            return Err("speech_threshold must be within 0..=1".to_owned());
        }
        if self.action_delay_ms > 10_000 {
            return Err("action_delay_ms must be <= 10000".to_owned());
        }
        if self.fallback_timeout_ms > 120_000 {
            return Err("fallback_timeout_ms must be <= 120000".to_owned());
        }
        if self.hard_max_ms == 0 || self.hard_max_ms > 600_000 {
            return Err("hard_max_ms must be within 1..=600000".to_owned());
        }
        if self.hard_max_ms < self.action_delay_ms {
            return Err("hard_max_ms must be >= action_delay_ms".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyDecision {
    Continue,
    Commit { reason: &'static str },
    Cancel { reason: &'static str },
}

/// Deterministic Tap-to-Start turn policy over server observations.
#[derive(Debug, Clone)]
pub struct StreamPolicy {
    config: StreamPolicyConfig,
    speech_seen: bool,
    eou_deadline_ms: Option<u64>,
    silence_deadline_ms: Option<u64>,
}

impl StreamPolicy {
    pub fn new(config: StreamPolicyConfig) -> Self {
        Self {
            config,
            speech_seen: false,
            eou_deadline_ms: None,
            silence_deadline_ms: None,
        }
    }

    pub fn config(&self) -> &StreamPolicyConfig {
        &self.config
    }

    pub fn speech_seen(&self) -> bool {
        self.speech_seen
    }

    pub fn on_transcript(&mut self, _now_ms: u64, text: &str) {
        if !text.trim().is_empty() {
            self.speech_seen = true;
        }
    }

    /// Activity observation over an input interval. Trailing silence after
    /// speech starts the fallback timeout; resumed speech clears it.
    pub fn on_activity(&mut self, now_ms: u64, speech_probability: f64) {
        if !speech_probability.is_finite() {
            return;
        }
        if speech_probability >= self.config.speech_threshold {
            self.speech_seen = true;
            self.silence_deadline_ms = None;
        } else if self.speech_seen
            && self.config.fallback_timeout_ms > 0
            && self.silence_deadline_ms.is_none()
        {
            self.silence_deadline_ms = Some(now_ms.saturating_add(self.config.fallback_timeout_ms));
        }
    }

    /// Named scalar observation. Only `turn_complete` affects policy:
    /// crossing the high threshold arms commit after the action delay; a
    /// below-threshold value before the deadline disarms it.
    pub fn on_observation(&mut self, now_ms: u64, name: &str, value: f64) {
        if name != "turn_complete" || !value.is_finite() {
            return;
        }
        if value >= self.config.turn_complete_threshold {
            if self.eou_deadline_ms.is_none() {
                self.eou_deadline_ms = Some(now_ms.saturating_add(self.config.action_delay_ms));
            }
        } else {
            self.eou_deadline_ms = None;
        }
    }

    pub fn decide(&mut self, now_ms: u64) -> PolicyDecision {
        if now_ms >= self.config.hard_max_ms {
            return PolicyDecision::Commit { reason: "hard_max" };
        }
        if let Some(deadline) = self.eou_deadline_ms {
            if now_ms >= deadline {
                return PolicyDecision::Commit {
                    reason: "turn_complete",
                };
            }
        }
        if let Some(deadline) = self.silence_deadline_ms {
            if now_ms >= deadline {
                return PolicyDecision::Commit {
                    reason: "fallback_timeout",
                };
            }
        }
        PolicyDecision::Continue
    }

    pub fn next_deadline_ms(&self) -> Option<u64> {
        let deadlines = [
            Some(self.config.hard_max_ms),
            self.eou_deadline_ms,
            self.silence_deadline_ms,
        ];
        deadlines.into_iter().flatten().min()
    }

    pub fn user_done(&mut self) -> PolicyDecision {
        PolicyDecision::Commit { reason: "tap_done" }
    }

    pub fn user_cancel(&mut self) -> PolicyDecision {
        PolicyDecision::Cancel {
            reason: "cancelled",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_stream_endpoints() {
        assert_eq!(
            normalize_stream_url("ws://127.0.0.1:8088").unwrap(),
            "ws://127.0.0.1:8088/v1/stream"
        );
        assert_eq!(
            normalize_stream_url("http://127.0.0.1:8088/").unwrap(),
            "ws://127.0.0.1:8088/v1/stream"
        );
        assert_eq!(
            normalize_stream_url("127.0.0.1:8088/v1/stream").unwrap(),
            "ws://127.0.0.1:8088/v1/stream"
        );
        assert!(normalize_stream_url("wss://example.test").is_err());
    }

    #[test]
    fn policy_action_delay_and_cancel_on_low_observation() {
        let mut policy = StreamPolicy::new(StreamPolicyConfig::default());
        policy.on_observation(1_000, "turn_complete", 0.9);
        assert_eq!(policy.decide(1_100), PolicyDecision::Continue);
        assert_eq!(
            policy.decide(1_200),
            PolicyDecision::Commit {
                reason: "turn_complete"
            }
        );

        let mut policy = StreamPolicy::new(StreamPolicyConfig::default());
        policy.on_observation(1_000, "turn_complete", 0.95);
        policy.on_observation(1_100, "turn_complete", 0.2);
        assert_eq!(policy.decide(1_500), PolicyDecision::Continue);
        // Unknown observation names are ignored.
        policy.on_observation(1_500, "speech_future_2s", 1.0);
        assert_eq!(policy.decide(1_600), PolicyDecision::Continue);
    }

    #[test]
    fn policy_fallback_timeout_tracks_trailing_silence() {
        let mut policy = StreamPolicy::new(StreamPolicyConfig::default());
        policy.on_activity(100, 0.9);
        policy.on_activity(200, 0.1);
        assert_eq!(policy.decide(2_000), PolicyDecision::Continue);
        assert_eq!(
            policy.decide(3_200),
            PolicyDecision::Commit {
                reason: "fallback_timeout"
            }
        );
        // Resumed speech clears the fallback timer.
        let mut policy = StreamPolicy::new(StreamPolicyConfig::default());
        policy.on_activity(100, 0.9);
        policy.on_activity(200, 0.1);
        policy.on_activity(1_000, 0.8);
        assert_eq!(policy.decide(4_000), PolicyDecision::Continue);
        policy.on_activity(4_100, 0.1);
        assert_eq!(
            policy.decide(7_100),
            PolicyDecision::Commit {
                reason: "fallback_timeout"
            }
        );
    }

    #[test]
    fn policy_hard_cap_and_user_decisions() {
        let mut policy = StreamPolicy::new(StreamPolicyConfig::default());
        assert_eq!(policy.decide(29_999), PolicyDecision::Continue);
        assert_eq!(
            policy.decide(30_000),
            PolicyDecision::Commit { reason: "hard_max" }
        );
        let mut policy = StreamPolicy::new(StreamPolicyConfig::default());
        assert_eq!(
            policy.user_done(),
            PolicyDecision::Commit { reason: "tap_done" }
        );
        assert_eq!(
            policy.user_cancel(),
            PolicyDecision::Cancel {
                reason: "cancelled"
            }
        );
    }

    #[test]
    fn policy_config_from_options_ignores_non_policy_keys() {
        let options = BTreeMap::from([
            ("language".to_owned(), json!("en")),
            ("turn_complete_threshold".to_owned(), json!(0.7)),
            ("action_delay_ms".to_owned(), json!(150)),
            ("fallback_timeout_ms".to_owned(), json!(0)),
            ("hard_max_ms".to_owned(), json!(5000)),
        ]);
        let config = StreamPolicyConfig::from_options(&options).unwrap();
        assert_eq!(config.turn_complete_threshold, 0.7);
        assert_eq!(config.action_delay_ms, 150);
        assert_eq!(config.fallback_timeout_ms, 0);
        assert_eq!(config.hard_max_ms, 5000);
        assert!(StreamPolicyConfig::from_options(&BTreeMap::from([(
            "turn_complete_threshold".to_owned(),
            json!(2.0)
        )]))
        .is_err());
    }
}
