//! Per-connection web surface session implementing the `mh.surface.v1`
//! WebSocket subset: handshake, PTT state machine, 24-byte binary PCM16
//! framing, shared `VoicePipeline` turns, generations/cancel, and graceful
//! close.

use crate::attachments::AttachmentInfo;
use crate::http::PrefixedStream;
use crate::streaming::{spawn_stream_worker, StreamNotice, StreamingHandle};
use crate::WebRuntime;
use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use media_hub_protocol::surface::{
    SurfaceFrameHeader, SurfaceFrameKind, SurfaceSampleFormat, SURFACE_HEADER_BYTES,
};
use media_hub_protocol::StreamId;
use media_hub_voice::{CancelToken, TranscriptSource, TurnEvent, VoicePipeline};
use serde_json::{json, Map, Value};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

const PROTOCOL: &str = "mh.surface.v1";
const INPUT_STREAM_ID: u32 = 1;
const OUTPUT_STREAM_ID: u32 = 2;
const SAMPLE_RATE: u32 = 24_000;
const MIN_INPUT_FRAMES: u64 = 480; // 20 ms at 24 kHz
const SILENCE_DBFS: f32 = -50.0;
const MAX_TEXT_CHARS: usize = 4_000;
const OUTPUT_FADE_MS: u32 = 50;
const PLAYBACK_FALLBACK_GRACE_MS: u64 = 1_500;
const MAX_TURN_BACKLOG: usize = 128;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Idle,
    Listening,
    Thinking,
    Speaking,
}

pub(crate) enum Inbound {
    Ws(Message),
    WsError(String),
    Closed,
    Turn {
        turn_id: u64,
        generation: u32,
        event: TurnEvent,
    },
    Done {
        turn_id: u64,
        generation: u32,
    },
    Stream {
        turn_id: u64,
        generation: u32,
        notice: StreamNotice,
    },
}

struct Listening {
    turn_id: u64,
    generation: u32,
    started: Instant,
    pcm: Vec<u8>,
    frames_24k: u64,
    attachments: Vec<AttachmentInfo>,
    stream: Option<StreamingHandle>,
}

struct ActiveTurn {
    turn_id: u64,
    generation: u32,
    cancel: CancelToken,
    anchor: Instant,
    record_ms: f64,
    asr_ms: f64,
    chat_ms: f64,
    cost_usd: Option<f64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    session_id: Option<String>,
    gate: Option<String>,
    phrases: usize,
    tts_ttfa_ms: Option<f64>,
    end_to_first_audio_ms: Option<f64>,
    tts_total_ms: Option<f64>,
    playback_ms: Option<f64>,
    output_start_frame: u64,
    output_frames_24k: u64,
    tts_done: bool,
    playback_done_received: bool,
    playback_deadline: Option<Instant>,
    attachments: Vec<AttachmentInfo>,
}

impl ActiveTurn {
    fn new(
        turn_id: u64,
        generation: u32,
        record_ms: f64,
        anchor: Instant,
        attachments: Vec<AttachmentInfo>,
    ) -> Self {
        Self {
            turn_id,
            generation,
            cancel: CancelToken::new(),
            anchor,
            record_ms,
            asr_ms: 0.0,
            chat_ms: 0.0,
            cost_usd: None,
            input_tokens: None,
            output_tokens: None,
            session_id: None,
            gate: None,
            phrases: 0,
            tts_ttfa_ms: None,
            end_to_first_audio_ms: None,
            tts_total_ms: None,
            playback_ms: None,
            output_start_frame: 0,
            output_frames_24k: 0,
            tts_done: false,
            playback_done_received: false,
            playback_deadline: None,
            attachments,
        }
    }

    fn timing_value(&self, final_timing: bool) -> Value {
        let mut obj = Map::new();
        obj.insert("type".into(), json!("turn.timing"));
        obj.insert("turn_id".into(), json!(self.turn_id));
        obj.insert("generation".into(), json!(self.generation));
        obj.insert("record_ms".into(), json!(self.record_ms));
        obj.insert("asr_ms".into(), json!(self.asr_ms));
        obj.insert("chat_ms".into(), json!(self.chat_ms));
        if let Some(value) = self.tts_ttfa_ms {
            obj.insert("tts_ttfa_ms".into(), json!(value));
        }
        if let Some(value) = self.end_to_first_audio_ms {
            obj.insert("end_to_first_audio_ms".into(), json!(value));
        }
        if let Some(value) = self.tts_total_ms {
            obj.insert("tts_total_ms".into(), json!(value));
        }
        if let Some(value) = self.playback_ms {
            obj.insert("playback_ms".into(), json!(value));
        }
        if let Some(value) = self.cost_usd {
            obj.insert("cost_usd".into(), json!(value));
        }
        if let Some(value) = self.input_tokens {
            obj.insert("input_tokens".into(), json!(value));
        }
        if let Some(value) = self.output_tokens {
            obj.insert("output_tokens".into(), json!(value));
        }
        if let Some(value) = &self.gate {
            obj.insert("gate".into(), json!(value));
        }
        if let Some(value) = &self.session_id {
            obj.insert("session_id".into(), json!(value));
        }
        obj.insert("phrases".into(), json!(self.phrases));
        obj.insert("final".into(), json!(final_timing));
        Value::Object(obj)
    }
}

enum TurnJob {
    Wav {
        bytes: Vec<u8>,
        filename: &'static str,
    },
    Text(String),
}

struct InputError {
    code: &'static str,
    message: String,
}

impl InputError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

struct Session {
    runtime: Arc<WebRuntime>,
    inbound_tx: mpsc::Sender<Inbound>,
    session_id: String,
    hello_received: bool,
    pipeline: Option<Arc<VoicePipeline>>,
    generation: u32,
    next_turn_id: u64,
    status: Status,
    listening: Option<Listening>,
    active: Option<ActiveTurn>,
    closed: bool,
}

pub(crate) async fn handle_websocket<S>(
    stream: S,
    runtime: Arc<WebRuntime>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let ws = match tokio_tungstenite::accept_async(stream).await {
        Ok(ws) => ws,
        Err(err) => {
            tracing::debug!(%err, "websocket handshake failed");
            return Ok(());
        }
    };
    let (mut sink, mut stream) = ws.split();
    let (inbound_tx, mut inbound_rx) = mpsc::channel::<Inbound>(MAX_TURN_BACKLOG);
    let reader_tx = inbound_tx.clone();
    let reader = tokio::spawn(async move {
        loop {
            match stream.next().await {
                Some(Ok(message)) => {
                    if reader_tx.send(Inbound::Ws(message)).await.is_err() {
                        break;
                    }
                }
                Some(Err(err)) => {
                    let _ = reader_tx.send(Inbound::WsError(err.to_string())).await;
                    break;
                }
                None => {
                    let _ = reader_tx.send(Inbound::Closed).await;
                    break;
                }
            }
        }
    });

    let mut session = Session::new(Arc::clone(&runtime), inbound_tx);
    let result = session.run(&mut sink, &mut inbound_rx, &mut shutdown).await;
    if let Some(active) = session.active.take() {
        active.cancel.cancel();
    }
    session.listening = None;
    session.record(
        "web.session.close",
        json!({"reason": if result.is_ok() { "closed" } else { "error" }}),
    );
    let _ = tokio::time::timeout(Duration::from_millis(300), sink.send(Message::Close(None))).await;
    reader.abort();
    let _ = reader.await;
    result
}

impl Session {
    fn new(runtime: Arc<WebRuntime>, inbound_tx: mpsc::Sender<Inbound>) -> Self {
        let number = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        Self {
            runtime,
            inbound_tx,
            session_id: format!("w-{number:04x}"),
            hello_received: false,
            pipeline: None,
            generation: 0,
            next_turn_id: 0,
            status: Status::Idle,
            listening: None,
            active: None,
            closed: false,
        }
    }

    fn record(&self, kind: &str, payload: Value) {
        if let Some(events) = &self.runtime.events {
            events.record(kind, Some(&self.session_id), payload);
        }
    }

    fn bump_generation(&mut self) -> (u32, u32) {
        let old = self.generation;
        let mut new = old.wrapping_add(1);
        if new == 0 {
            new = 1;
        }
        self.generation = new;
        (old, new)
    }

    fn allocate_turn(&mut self) -> u64 {
        self.next_turn_id += 1;
        self.next_turn_id
    }

    /// Validate optional `attachments` on `ptt.down` / `text.send`: a bounded
    /// list of uploaded attachment ids (or metadata objects with an `id`).
    fn resolve_attachments(
        &self,
        obj: &Map<String, Value>,
    ) -> Result<Vec<AttachmentInfo>, InputError> {
        let raw = match obj.get("attachments") {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(Value::Array(items)) => items,
            Some(_) => {
                return Err(InputError::new(
                    "bad_attachments",
                    "attachments must be an array of attachment ids",
                ));
            }
        };
        if raw.len() > self.runtime.config.max_attachments_per_turn {
            return Err(InputError::new(
                "too_many_attachments",
                format!(
                    "at most {} attachments are allowed per turn",
                    self.runtime.config.max_attachments_per_turn
                ),
            ));
        }
        let mut ids = Vec::new();
        for item in raw {
            let id = match item {
                Value::String(id) => id.trim().to_owned(),
                Value::Object(map) => map
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_owned(),
                _ => {
                    return Err(InputError::new(
                        "bad_attachments",
                        "attachments entries must be ids or objects with an id",
                    ));
                }
            };
            if id.is_empty() {
                return Err(InputError::new(
                    "bad_attachments",
                    "attachment id must not be empty",
                ));
            }
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let Some(store) = &self.runtime.attachments else {
            return Err(InputError::new(
                "attachments_unavailable",
                "attachment store is not configured in this hub runtime",
            ));
        };
        let mut attachments = Vec::with_capacity(ids.len());
        let mut total_bytes = 0u64;
        for id in ids {
            match store.get_metadata(&id) {
                Ok(Some(info)) => {
                    total_bytes = total_bytes.saturating_add(info.size);
                    attachments.push(info);
                }
                Ok(None) => {
                    return Err(InputError::new(
                        "attachment_not_found",
                        format!("attachment '{id}' was not found"),
                    ));
                }
                Err(err) => {
                    tracing::warn!(%err, "attachment lookup failed");
                    return Err(InputError::new(
                        "attachment_store_error",
                        "failed to read attachment metadata",
                    ));
                }
            }
        }
        if total_bytes > self.runtime.config.max_attachment_turn_bytes {
            return Err(InputError::new(
                "attachments_too_large",
                format!(
                    "attachments exceed the {}-byte per-turn limit",
                    self.runtime.config.max_attachment_turn_bytes
                ),
            ));
        }
        Ok(attachments)
    }

    async fn emit_attachment_added<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        turn_id: u64,
        generation: u32,
        attachments: &[AttachmentInfo],
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        if attachments.is_empty() {
            return Ok(());
        }
        self.record(
            "attachment.added",
            json!({
                "turn_id": turn_id,
                "generation": generation,
                "attachments": attachments,
            }),
        );
        send_json(
            sink,
            &json!({
                "type": "attachment.added",
                "turn_id": turn_id,
                "generation": generation,
                "attachments": attachments,
            }),
        )
        .await
    }

    async fn run<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        inbound_rx: &mut mpsc::Receiver<Inbound>,
        shutdown: &mut watch::Receiver<bool>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        loop {
            if *shutdown.borrow() {
                break;
            }
            let deadline = match self
                .active
                .as_ref()
                .and_then(|active| active.playback_deadline)
            {
                Some(deadline) => tokio::time::Instant::from_std(deadline),
                None => tokio::time::Instant::now() + Duration::from_secs(3600),
            };
            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    self.handle_playback_deadline(sink).await?;
                }
                inbound = inbound_rx.recv() => {
                    match inbound {
                        Some(Inbound::Ws(message)) => self.handle_ws_message(sink, message).await?,
                        Some(Inbound::WsError(err)) => {
                            tracing::debug!(%err, "websocket read error");
                            break;
                        }
                        Some(Inbound::Closed) | None => break,
                        Some(Inbound::Turn { turn_id, generation, event }) => {
                            self.handle_turn_event(sink, turn_id, generation, event).await?;
                        }
                        Some(Inbound::Done { turn_id, generation }) => {
                            self.handle_turn_done(sink, turn_id, generation).await?;
                        }
                        Some(Inbound::Stream { turn_id, generation, notice }) => {
                            self.handle_stream_notice(sink, turn_id, generation, notice).await?;
                        }
                    }
                }
            }
            if self.closed {
                break;
            }
        }
        Ok(())
    }

    async fn handle_ws_message<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        message: Message,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        match message {
            Message::Text(text) => self.handle_text(sink, text.as_str()).await,
            Message::Binary(bytes) => self.handle_binary(sink, &bytes).await,
            Message::Ping(payload) => send_message(sink, Message::Pong(payload)).await,
            Message::Pong(_) => Ok(()),
            Message::Close(_) => {
                self.closed = true;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn handle_text<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        text: &str,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(err) => {
                self.record(
                    "web.error",
                    json!({"code": "bad_json", "message": err.to_string()}),
                );
                return send_error(
                    sink,
                    "bad_json",
                    &format!("invalid JSON: {err}"),
                    None,
                    Some(self.generation),
                    false,
                )
                .await;
            }
        };
        let Some(obj) = value.as_object() else {
            self.record(
                "web.error",
                json!({"code": "bad_event", "message": "event must be a JSON object"}),
            );
            return send_error(
                sink,
                "bad_event",
                "event must be a JSON object",
                None,
                Some(self.generation),
                false,
            )
            .await;
        };
        let Some(event_type) = obj.get("type").and_then(Value::as_str) else {
            self.record(
                "web.error",
                json!({"code": "missing_type", "message": "event is missing type"}),
            );
            return send_error(
                sink,
                "missing_type",
                "event is missing string field 'type'",
                None,
                Some(self.generation),
                false,
            )
            .await;
        };

        if !self.hello_received && event_type != "hello" {
            if event_type == "ping" {
                return handle_ping(sink, obj).await;
            }
            self.record(
                "web.error",
                json!({"code": "hello_required", "event": event_type}),
            );
            return send_error(
                sink,
                "hello_required",
                "send a hello event before other events",
                None,
                Some(self.generation),
                false,
            )
            .await;
        }

        match event_type {
            "hello" => self.handle_hello(sink, obj).await,
            "ptt.down" => self.handle_ptt_down(sink, obj).await,
            "ptt.up" => self.handle_ptt_up(sink).await,
            "interrupt" => self.handle_interrupt(sink).await,
            "playback.done" => self.handle_playback_done(sink, obj).await,
            "new" => self.handle_new(sink).await,
            "text.send" => self.handle_text_send(sink, obj).await,
            "ping" => handle_ping(sink, obj).await,
            other => {
                self.record(
                    "web.error",
                    json!({"code": "unknown_event", "event": other}),
                );
                send_error(
                    sink,
                    "unknown_event",
                    &format!("unknown event type '{other}'"),
                    None,
                    Some(self.generation),
                    false,
                )
                .await
            }
        }
    }

    async fn handle_hello<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        obj: &Map<String, Value>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        if self.hello_received {
            return send_error(
                sink,
                "already_hello",
                "hello was already received",
                None,
                Some(self.generation),
                false,
            )
            .await;
        }
        let protocol = obj.get("protocol").and_then(Value::as_str).unwrap_or("");
        if protocol != PROTOCOL {
            self.closed = true;
            return send_error(
                sink,
                "protocol_unsupported",
                &format!("unsupported protocol '{protocol}' (expected {PROTOCOL})"),
                None,
                Some(self.generation),
                true,
            )
            .await;
        }
        let surface_id = obj.get("surface_id").and_then(Value::as_str).unwrap_or("");
        if surface_id != self.runtime.config.surface_id {
            self.closed = true;
            return send_error(
                sink,
                "surface_mismatch",
                &format!(
                    "surface_id '{surface_id}' does not match configured '{}'",
                    self.runtime.config.surface_id
                ),
                None,
                Some(self.generation),
                true,
            )
            .await;
        }
        if let Some(capabilities) = obj.get("capabilities").and_then(Value::as_object) {
            if let Some(codecs) = capabilities.get("codecs").and_then(Value::as_array) {
                if !codecs.iter().any(|codec| codec.as_str() == Some("pcm16")) {
                    self.closed = true;
                    return send_error(
                        sink,
                        "codec_unsupported",
                        "v0 requires the pcm16 codec",
                        None,
                        Some(self.generation),
                        true,
                    )
                    .await;
                }
            }
            for side in ["input", "output"] {
                if let Some(geometry) = capabilities.get(side).and_then(Value::as_object) {
                    let sample_rate = geometry
                        .get("sample_rate")
                        .and_then(Value::as_u64)
                        .unwrap_or(SAMPLE_RATE as u64);
                    let channels = geometry
                        .get("channels")
                        .and_then(Value::as_u64)
                        .unwrap_or(1);
                    let format = geometry
                        .get("format")
                        .and_then(Value::as_str)
                        .unwrap_or("pcm16");
                    if sample_rate != SAMPLE_RATE as u64 || channels != 1 || format != "pcm16" {
                        self.closed = true;
                        return send_error(
                            sink,
                            "geometry_unsupported",
                            "v0 supports 24000 Hz mono pcm16 only",
                            None,
                            Some(self.generation),
                            true,
                        )
                        .await;
                    }
                }
            }
        }
        let pipeline = match self.runtime.pipeline_factory.create() {
            Ok(pipeline) => pipeline,
            Err(err) => {
                self.closed = true;
                self.record(
                    "web.error",
                    json!({"code": "pipeline_unavailable", "message": err}),
                );
                return send_error(
                    sink,
                    "pipeline_unavailable",
                    &err,
                    None,
                    Some(self.generation),
                    true,
                )
                .await;
            }
        };
        self.pipeline = Some(pipeline);
        self.hello_received = true;
        self.record(
            "web.session.open",
            json!({
                "surface_id": self.runtime.config.surface_id,
                "codec": "pcm16",
                "protocol": PROTOCOL,
            }),
        );
        let welcome = json!({
            "type": "welcome",
            "protocol": PROTOCOL,
            "surface_id": self.runtime.config.surface_id,
            "session_id": self.session_id,
            "codec": "pcm16",
            "streams": {"input": INPUT_STREAM_ID, "output": OUTPUT_STREAM_ID},
            "input": {"sample_rate": SAMPLE_RATE, "channels": 1, "format": "pcm16"},
            "output": {"sample_rate": SAMPLE_RATE, "channels": 1, "format": "pcm16"},
            "companion": self.runtime.companion_name,
            "limits": {
                "max_input_bytes": self.runtime.config.max_input_bytes,
                "max_attachment_bytes": self.runtime.config.max_attachment_bytes,
                "max_attachment_turn_bytes": self.runtime.config.max_attachment_turn_bytes,
                "max_attachments_per_turn": self.runtime.config.max_attachments_per_turn,
            },
        });
        send_json(sink, &welcome).await
    }

    async fn handle_ptt_down<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        obj: &Map<String, Value>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let attachments = match self.resolve_attachments(obj) {
            Ok(attachments) => attachments,
            Err(err) => {
                return send_error(
                    sink,
                    err.code,
                    &err.message,
                    None,
                    Some(self.generation),
                    false,
                )
                .await;
            }
        };
        let was_speaking = self.status == Status::Speaking;
        if let Some(active) = self.active.take() {
            active.cancel.cancel();
        }
        self.listening = None;
        let (old_generation, new_generation) = self.bump_generation();
        if was_speaking {
            send_output_cancel(sink, old_generation, OUTPUT_FADE_MS).await?;
            self.record(
                "web.output.cancel",
                json!({
                    "generation": old_generation,
                    "fade_ms": OUTPUT_FADE_MS,
                    "reason": "ptt.down",
                }),
            );
        }
        let turn_id = self.allocate_turn();
        let stream = self.runtime.stream_asr.as_ref().map(|config| {
            spawn_stream_worker(
                Arc::clone(config),
                turn_id,
                new_generation,
                self.inbound_tx.clone(),
            )
        });
        self.listening = Some(Listening {
            turn_id,
            generation: new_generation,
            started: Instant::now(),
            pcm: Vec::new(),
            frames_24k: 0,
            attachments: attachments.clone(),
            stream,
        });
        self.status = Status::Listening;
        send_state(sink, "listening", new_generation, Some(turn_id)).await?;
        self.emit_attachment_added(sink, turn_id, new_generation, &attachments)
            .await
    }

    async fn handle_ptt_up<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        self.handle_ptt_up_with_commit(sink, None).await
    }

    async fn handle_ptt_up_with_commit<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        stream_commit: Option<(&str, u64)>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let Some(listening) = self.listening.take() else {
            return send_error(
                sink,
                "not_listening",
                "ptt.up received without an active recording",
                None,
                Some(self.generation),
                false,
            )
            .await;
        };
        if self.status != Status::Listening {
            return send_error(
                sink,
                "not_listening",
                "ptt.up received while not listening",
                Some(listening.turn_id),
                Some(listening.generation),
                false,
            )
            .await;
        }
        let peak_db = pcm_peak_db(&listening.pcm);
        if listening.frames_24k < MIN_INPUT_FRAMES || peak_db < SILENCE_DBFS {
            let code = if listening.frames_24k < MIN_INPUT_FRAMES {
                "too_short"
            } else {
                "silence"
            };
            let message = if code == "too_short" {
                format!(
                    "recording too short ({} frames; hold a bit longer)",
                    listening.frames_24k
                )
            } else {
                format!("heard only silence (peak {peak_db:.1} dBFS)")
            };
            let (old_generation, new_generation) = self.bump_generation();
            self.status = Status::Idle;
            self.record(
                "web.error",
                json!({"code": code, "message": message, "turn_id": listening.turn_id}),
            );
            send_error(
                sink,
                code,
                &message,
                Some(listening.turn_id),
                Some(old_generation),
                false,
            )
            .await?;
            return send_state(sink, "idle", new_generation, None).await;
        }
        let Some(pipeline) = self.pipeline.clone() else {
            self.status = Status::Idle;
            return send_error(
                sink,
                "pipeline_unavailable",
                "voice pipeline is not configured",
                Some(listening.turn_id),
                Some(self.generation),
                false,
            )
            .await;
        };
        if stream_commit.is_none() && listening.stream.is_some() {
            let elapsed_ms = listening
                .started
                .elapsed()
                .as_millis()
                .min(u64::MAX as u128) as u64;
            self.record(
                "web.stream.commit",
                json!({
                    "turn_id": listening.turn_id,
                    "generation": listening.generation,
                    "reason": "tap_done",
                    "elapsed_ms": elapsed_ms,
                }),
            );
        }
        let wav = pcm16_mono_to_wav(&listening.pcm, SAMPLE_RATE);
        let record_ms = listening.started.elapsed().as_secs_f64() * 1000.0;
        let attachment_ids: Vec<&str> = listening
            .attachments
            .iter()
            .map(|attachment| attachment.id.as_str())
            .collect();
        let active = ActiveTurn::new(
            listening.turn_id,
            listening.generation,
            record_ms,
            Instant::now(),
            listening.attachments.clone(),
        );
        let cancel = active.cancel.clone();
        self.active = Some(active);
        self.status = Status::Thinking;
        self.record(
            "web.turn",
            json!({
                "turn_id": listening.turn_id,
                "generation": listening.generation,
                "input": "voice",
                "record_ms": record_ms,
                "frames": listening.frames_24k,
                "bytes": listening.pcm.len(),
                "peak_dbfs": peak_db,
                "attachment_ids": attachment_ids,
            }),
        );
        spawn_turn_worker(
            self.inbound_tx.clone(),
            pipeline,
            listening.turn_id,
            listening.generation,
            TurnJob::Wav {
                bytes: wav,
                filename: "utterance.wav",
            },
            cancel,
        );
        send_state(
            sink,
            "thinking",
            listening.generation,
            Some(listening.turn_id),
        )
        .await
    }

    async fn handle_text_send<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        obj: &Map<String, Value>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let text = obj
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_owned();
        if text.is_empty() {
            return send_error(
                sink,
                "empty_text",
                "text.send requires non-empty text",
                None,
                Some(self.generation),
                false,
            )
            .await;
        }
        let char_count = text.chars().count();
        if char_count > MAX_TEXT_CHARS {
            return send_error(
                sink,
                "text_too_long",
                &format!("text exceeds {MAX_TEXT_CHARS} characters"),
                None,
                Some(self.generation),
                false,
            )
            .await;
        }
        let attachments = match self.resolve_attachments(obj) {
            Ok(attachments) => attachments,
            Err(err) => {
                return send_error(
                    sink,
                    err.code,
                    &err.message,
                    None,
                    Some(self.generation),
                    false,
                )
                .await;
            }
        };
        let Some(pipeline) = self.pipeline.clone() else {
            return send_error(
                sink,
                "pipeline_unavailable",
                "voice pipeline is not configured",
                None,
                Some(self.generation),
                false,
            )
            .await;
        };
        let was_speaking = self.status == Status::Speaking;
        if let Some(active) = self.active.take() {
            active.cancel.cancel();
        }
        self.listening = None;
        let (old_generation, new_generation) = self.bump_generation();
        if was_speaking {
            send_output_cancel(sink, old_generation, OUTPUT_FADE_MS).await?;
            self.record(
                "web.output.cancel",
                json!({
                    "generation": old_generation,
                    "fade_ms": OUTPUT_FADE_MS,
                    "reason": "text.send",
                }),
            );
        }
        let turn_id = self.allocate_turn();
        let attachment_ids: Vec<&str> = attachments
            .iter()
            .map(|attachment| attachment.id.as_str())
            .collect();
        let active = ActiveTurn::new(
            turn_id,
            new_generation,
            0.0,
            Instant::now(),
            attachments.clone(),
        );
        let cancel = active.cancel.clone();
        self.active = Some(active);
        self.status = Status::Thinking;
        self.record(
            "web.turn",
            json!({
                "turn_id": turn_id,
                "generation": new_generation,
                "input": "text",
                "chars": char_count,
                "attachment_ids": attachment_ids,
            }),
        );
        send_state(sink, "thinking", new_generation, Some(turn_id)).await?;
        self.emit_attachment_added(sink, turn_id, new_generation, &attachments)
            .await?;
        spawn_turn_worker(
            self.inbound_tx.clone(),
            pipeline,
            turn_id,
            new_generation,
            TurnJob::Text(text),
            cancel,
        );
        Ok(())
    }

    async fn handle_interrupt<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        if self.status == Status::Idle {
            return Ok(());
        }
        let was_speaking = self.status == Status::Speaking;
        if let Some(active) = self.active.take() {
            active.cancel.cancel();
        }
        self.listening = None;
        let (old_generation, new_generation) = self.bump_generation();
        self.status = Status::Idle;
        if was_speaking {
            send_output_cancel(sink, old_generation, OUTPUT_FADE_MS).await?;
        }
        self.record(
            "web.output.cancel",
            json!({
                "generation": old_generation,
                "fade_ms": OUTPUT_FADE_MS,
                "reason": "interrupt",
            }),
        );
        send_state(sink, "idle", new_generation, None).await
    }

    async fn handle_new<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let was_speaking = self.status == Status::Speaking;
        if let Some(active) = self.active.take() {
            active.cancel.cancel();
        }
        self.listening = None;
        if let Some(pipeline) = &self.pipeline {
            pipeline.reset();
        }
        let (old_generation, new_generation) = self.bump_generation();
        self.next_turn_id = 0;
        self.status = Status::Idle;
        if was_speaking {
            send_output_cancel(sink, old_generation, OUTPUT_FADE_MS).await?;
        }
        self.record(
            "web.conversation.reset",
            json!({"generation": new_generation}),
        );
        send_state(sink, "idle", new_generation, None).await
    }

    async fn handle_playback_done<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        obj: &Map<String, Value>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let Some(active) = self.active.as_ref() else {
            return Ok(());
        };
        if let Some(generation) = obj.get("generation").and_then(Value::as_u64) {
            let generation = generation as u32;
            if generation != active.generation && generation != self.generation {
                return Ok(());
            }
        }
        let turn_id = active.turn_id;
        let active_generation = active.generation;
        let tts_done = active.tts_done;
        if tts_done {
            self.active = None;
            self.status = Status::Idle;
            self.record(
                "web.playback.done",
                json!({
                    "turn_id": turn_id,
                    "generation": active_generation,
                    "frames_played": obj.get("frames_played").cloned().unwrap_or(Value::Null),
                }),
            );
            send_state(sink, "idle", self.generation, None).await
        } else {
            if let Some(active) = self.active.as_mut() {
                active.playback_done_received = true;
            }
            Ok(())
        }
    }

    async fn handle_binary<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        bytes: &[u8],
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        if !self.hello_received {
            return send_error(
                sink,
                "hello_required",
                "send a hello event before binary frames",
                None,
                Some(self.generation),
                false,
            )
            .await;
        }
        if bytes.len() < SURFACE_HEADER_BYTES {
            return send_error(
                sink,
                "bad_frame",
                "binary frame is shorter than the 24-byte header",
                None,
                Some(self.generation),
                false,
            )
            .await;
        }
        let header = match SurfaceFrameHeader::decode(bytes) {
            Ok(header) => header,
            Err(err) => {
                return send_error(
                    sink,
                    "bad_frame",
                    &format!("invalid frame header: {err}"),
                    None,
                    Some(self.generation),
                    false,
                )
                .await;
            }
        };
        if header.kind != SurfaceFrameKind::Input
            || header.format != SurfaceSampleFormat::Pcm16Le
            || header.channels != 1
            || header.sample_rate != SAMPLE_RATE
        {
            return send_error(
                sink,
                "unsupported_audio",
                "v0 input frames must be 24000 Hz mono PCM16LE",
                None,
                Some(self.generation),
                false,
            )
            .await;
        }
        if self.status != Status::Listening {
            return Ok(());
        }
        let Some(listening) = self.listening.as_ref() else {
            return Ok(());
        };
        if header.generation != listening.generation {
            return Ok(());
        }
        let turn_id = listening.turn_id;
        let generation = listening.generation;
        let payload = &bytes[SURFACE_HEADER_BYTES..];
        if !payload.len().is_multiple_of(2) {
            return send_error(
                sink,
                "bad_frame",
                "PCM16 payload has an odd byte length",
                Some(turn_id),
                Some(generation),
                false,
            )
            .await;
        }
        let limit = self.runtime.config.max_input_bytes;
        if listening.pcm.len() + payload.len() > limit {
            let _ = self.listening.take();
            let (old_generation, new_generation) = self.bump_generation();
            self.status = Status::Idle;
            let message = format!("recording exceeds the {limit}-byte input limit");
            self.record(
                "web.error",
                json!({"code": "input_too_large", "message": message, "turn_id": turn_id}),
            );
            send_error(
                sink,
                "input_too_large",
                &message,
                Some(turn_id),
                Some(old_generation),
                false,
            )
            .await?;
            return send_state(sink, "idle", new_generation, None).await;
        }
        if let Some(listening) = self.listening.as_mut() {
            listening.pcm.extend_from_slice(payload);
            listening.frames_24k += (payload.len() / 2) as u64;
            if let Some(stream) = &listening.stream {
                // Bound per-session queue; drop only if the streaming worker
                // is slower than real time (final ASR still has full buffer).
                if let Err(err) = stream.audio_tx.try_send(payload.to_vec()) {
                    tracing::debug!(%err, "stream audio queue dropped a frame");
                }
            }
        }
        Ok(())
    }

    async fn handle_stream_notice<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        turn_id: u64,
        generation: u32,
        notice: StreamNotice,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let matches = self.status == Status::Listening
            && self.listening.as_ref().is_some_and(|listening| {
                listening.turn_id == turn_id && listening.generation == generation
            });
        if !matches {
            // Stale events from a superseded listening window are ignored.
            return Ok(());
        }
        match notice {
            StreamNotice::Opened {
                stream_id,
                sample_rate,
                channels,
                model,
            } => {
                self.record(
                    "web.stream.open",
                    json!({
                        "turn_id": turn_id,
                        "generation": generation,
                        "stream_id": stream_id,
                        "model": model,
                        "sample_rate": sample_rate,
                        "channels": channels,
                        "protocol": media_hub_models::STREAM_PROTOCOL,
                    }),
                );
                Ok(())
            }
            StreamNotice::Commit {
                reason,
                elapsed_ms,
                stream_id,
                transcript_events,
                activity_events,
                observation_events,
            } => {
                self.record(
                    "web.stream.commit",
                    json!({
                        "turn_id": turn_id,
                        "generation": generation,
                        "reason": reason,
                        "elapsed_ms": elapsed_ms,
                        "stream_id": stream_id,
                        "transcript_events": transcript_events,
                        "activity_events": activity_events,
                        "observation_events": observation_events,
                    }),
                );
                self.handle_ptt_up_with_commit(sink, Some((&reason, elapsed_ms)))
                    .await
            }
            StreamNotice::Cancel { reason, stream_id } => {
                self.listening = None;
                let (_old_generation, new_generation) = self.bump_generation();
                self.status = Status::Idle;
                self.record(
                    "web.stream.cancel",
                    json!({
                        "turn_id": turn_id,
                        "generation": generation,
                        "reason": reason,
                        "stream_id": stream_id,
                    }),
                );
                send_error(
                    sink,
                    "stream_cancelled",
                    &format!("streaming recognition cancelled: {reason}"),
                    Some(turn_id),
                    Some(generation),
                    false,
                )
                .await?;
                send_state(sink, "idle", new_generation, None).await
            }
            StreamNotice::Error {
                message,
                stream_id,
                transcript_events,
                activity_events,
                observation_events,
            } => {
                // Streaming is a control/sensor path: on failure keep the
                // buffered listening window and allow Tap Done -> final ASR.
                self.record(
                    "web.stream.error",
                    json!({
                        "turn_id": turn_id,
                        "generation": generation,
                        "message": message,
                        "stream_id": stream_id,
                        "transcript_events": transcript_events,
                        "activity_events": activity_events,
                        "observation_events": observation_events,
                    }),
                );
                tracing::warn!(%message, turn_id, "streaming recognition failed; fallback to final ASR on Tap Done");
                Ok(())
            }
        }
    }

    async fn handle_turn_event<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        turn_id: u64,
        generation: u32,
        event: TurnEvent,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let matches = self.generation == generation
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.turn_id == turn_id && active.generation == generation);
        if !matches {
            return Ok(());
        }
        match event {
            TurnEvent::Transcript {
                source,
                text,
                elapsed_ms,
                ..
            } => {
                let attachments = if let Some(active) = self.active.as_mut() {
                    active.asr_ms = elapsed_ms;
                    active.attachments.clone()
                } else {
                    Vec::new()
                };
                let source = match source {
                    TranscriptSource::Asr => "asr",
                    TranscriptSource::Text => "text",
                };
                let attachment_ids: Vec<&str> = attachments
                    .iter()
                    .map(|attachment| attachment.id.as_str())
                    .collect();
                self.record(
                    "web.transcript",
                    json!({
                        "turn_id": turn_id,
                        "generation": generation,
                        "text": text,
                        "asr_ms": elapsed_ms,
                        "source": source,
                        "attachment_ids": attachment_ids,
                    }),
                );
                send_json(
                    sink,
                    &json!({
                        "type": "transcript",
                        "turn_id": turn_id,
                        "generation": generation,
                        "text": text,
                        "final": true,
                        "asr_ms": elapsed_ms,
                        "source": source,
                        "attachments": attachments,
                    }),
                )
                .await
            }
            TurnEvent::TranscriptEmpty { .. } => {
                if let Some(active) = self.active.take() {
                    active.cancel.cancel();
                }
                let (old_generation, new_generation) = self.bump_generation();
                self.status = Status::Idle;
                self.record(
                    "web.error",
                    json!({
                        "code": "no_speech",
                        "message": "No speech heard.",
                        "turn_id": turn_id,
                    }),
                );
                send_error(
                    sink,
                    "no_speech",
                    "No speech heard.",
                    Some(turn_id),
                    Some(old_generation),
                    false,
                )
                .await?;
                send_state(sink, "idle", new_generation, None).await
            }
            TurnEvent::Reply {
                text,
                elapsed_ms,
                cost_usd,
                input_tokens,
                output_tokens,
                session_id,
                plan,
                ..
            } => {
                let response_event;
                let timing_event;
                {
                    let Some(active) = self.active.as_mut() else {
                        return Ok(());
                    };
                    active.chat_ms = elapsed_ms;
                    active.cost_usd = cost_usd;
                    active.input_tokens = input_tokens;
                    active.output_tokens = output_tokens;
                    active.session_id = session_id;
                    active.gate = Some(plan.gate.clone());
                    active.phrases = plan.phrases.len();
                    let held = plan.held.is_some();
                    let mut response = Map::new();
                    response.insert("type".into(), json!("response.text"));
                    response.insert("turn_id".into(), json!(turn_id));
                    response.insert("generation".into(), json!(generation));
                    response.insert("text".into(), json!(text));
                    response.insert("final".into(), json!(true));
                    response.insert("held".into(), json!(held));
                    if let Some(offer) = &plan.offer {
                        response.insert("offer".into(), json!(offer));
                    }
                    if let Some(reason) = &plan.reason {
                        response.insert("reason".into(), json!(reason));
                    }
                    response_event = Value::Object(response);
                    timing_event = active.timing_value(false);
                }
                self.status = Status::Speaking;
                self.record(
                    "web.response",
                    json!({
                        "turn_id": turn_id,
                        "generation": generation,
                        "text": text,
                        "held": plan.held.is_some(),
                        "gate": plan.gate,
                        "chat_ms": elapsed_ms,
                        "cost_usd": cost_usd,
                    }),
                );
                send_json(sink, &response_event).await?;
                send_json(sink, &timing_event).await?;
                send_state(sink, "speaking", generation, Some(turn_id)).await
            }
            TurnEvent::AudioChunk {
                pcm,
                first_chunk_ms,
                ..
            } => {
                let binary = {
                    let Some(active) = self.active.as_mut() else {
                        return Ok(());
                    };
                    if active.end_to_first_audio_ms.is_none() {
                        active.end_to_first_audio_ms =
                            Some(active.anchor.elapsed().as_secs_f64() * 1000.0);
                    }
                    if active.tts_ttfa_ms.is_none() {
                        if let Some(ms) = first_chunk_ms {
                            active.tts_ttfa_ms = Some(ms);
                        }
                    }
                    let even_len = pcm.len() - (pcm.len() % 2);
                    if even_len == 0 {
                        return Ok(());
                    }
                    let frames_24k = even_len / 2;
                    let header = SurfaceFrameHeader::new(
                        SurfaceFrameKind::Output,
                        1,
                        SAMPLE_RATE,
                        StreamId(OUTPUT_STREAM_ID),
                        generation,
                        active.output_start_frame,
                    );
                    let mut frame = Vec::with_capacity(SURFACE_HEADER_BYTES + even_len);
                    frame.extend_from_slice(&header.encode());
                    frame.extend_from_slice(&pcm[..even_len]);
                    active.output_start_frame += (frames_24k as u64) * 2;
                    active.output_frames_24k += frames_24k as u64;
                    frame
                };
                send_message(sink, Message::Binary(binary.into())).await
            }
            TurnEvent::TtsDone {
                total_ms,
                first_chunk_ms,
                phrases,
                ..
            } => {
                let timing_event;
                let should_idle;
                {
                    let Some(active) = self.active.as_mut() else {
                        return Ok(());
                    };
                    active.tts_total_ms = Some(total_ms);
                    if active.tts_ttfa_ms.is_none() {
                        active.tts_ttfa_ms = Some(first_chunk_ms.unwrap_or(total_ms));
                    }
                    active.phrases = phrases;
                    active.tts_done = true;
                    let playback_ms = active.output_frames_24k as f64 / 24.0;
                    active.playback_ms = Some(playback_ms);
                    timing_event = active.timing_value(true);
                    should_idle = active.playback_done_received || active.output_frames_24k == 0;
                    if should_idle {
                        active.playback_deadline = None;
                    } else {
                        active.playback_deadline = Some(
                            Instant::now()
                                + Duration::from_millis(
                                    playback_ms.ceil() as u64 + PLAYBACK_FALLBACK_GRACE_MS,
                                ),
                        );
                    }
                }
                let mut payload = timing_event.clone();
                if let Some(map) = payload.as_object_mut() {
                    map.remove("type");
                }
                self.record("web.turn.timing", payload);
                send_json(sink, &timing_event).await?;
                if should_idle {
                    self.active = None;
                    self.status = Status::Idle;
                    send_state(sink, "idle", generation, None).await
                } else {
                    Ok(())
                }
            }
            TurnEvent::Error { stage, message, .. } => {
                let was_speaking = self.status == Status::Speaking;
                if let Some(active) = self.active.take() {
                    active.cancel.cancel();
                }
                let (old_generation, new_generation) = self.bump_generation();
                self.status = Status::Idle;
                let text = format!("{stage}: {message}");
                self.record(
                    "web.error",
                    json!({
                        "code": "pipeline_error",
                        "stage": stage,
                        "message": message,
                        "turn_id": turn_id,
                    }),
                );
                if was_speaking {
                    send_output_cancel(sink, old_generation, OUTPUT_FADE_MS).await?;
                }
                send_error(
                    sink,
                    "pipeline_error",
                    &text,
                    Some(turn_id),
                    Some(old_generation),
                    false,
                )
                .await?;
                send_state(sink, "idle", new_generation, None).await
            }
            TurnEvent::Cancelled { .. } => {
                if let Some(active) = self.active.take() {
                    active.cancel.cancel();
                }
                let (_old_generation, new_generation) = self.bump_generation();
                self.status = Status::Idle;
                send_state(sink, "idle", new_generation, None).await
            }
        }
    }

    async fn handle_turn_done<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
        turn_id: u64,
        generation: u32,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let matches = self.generation == generation
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.turn_id == turn_id && active.generation == generation);
        if !matches {
            return Ok(());
        }
        let waiting_for_playback = self.active.as_ref().is_some_and(|active| active.tts_done);
        if waiting_for_playback {
            return Ok(());
        }
        self.active = None;
        self.status = Status::Idle;
        send_state(sink, "idle", self.generation, None).await
    }

    async fn handle_playback_deadline<S>(
        &mut self,
        sink: &mut SplitSink<WebSocketStream<S>, Message>,
    ) -> io::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let expired = self.generation != 0
            && self.active.as_ref().is_some_and(|active| {
                active.generation == self.generation
                    && active.tts_done
                    && active
                        .playback_deadline
                        .is_some_and(|deadline| Instant::now() >= deadline)
            });
        if !expired {
            return Ok(());
        }
        let Some(active) = self.active.take() else {
            return Ok(());
        };
        self.status = Status::Idle;
        self.record(
            "web.playback.timeout",
            json!({"turn_id": active.turn_id, "generation": active.generation}),
        );
        send_state(sink, "idle", self.generation, None).await
    }
}

fn spawn_turn_worker(
    tx: mpsc::Sender<Inbound>,
    pipeline: Arc<VoicePipeline>,
    turn_id: u64,
    generation: u32,
    job: TurnJob,
    cancel: CancelToken,
) {
    tokio::task::spawn_blocking(move || {
        let mut emit = |event: TurnEvent| {
            let _ = tx.blocking_send(Inbound::Turn {
                turn_id,
                generation,
                event,
            });
        };
        let _summary = match job {
            TurnJob::Wav { bytes, filename } => {
                pipeline.run_turn_wav(turn_id, &bytes, filename, &cancel, &mut emit)
            }
            TurnJob::Text(text) => pipeline.run_turn_text(turn_id, &text, &cancel, &mut emit),
        };
        let _ = tx.blocking_send(Inbound::Done {
            turn_id,
            generation,
        });
    });
}

fn pcm_peak_db(pcm: &[u8]) -> f32 {
    let mut peak = 0i32;
    for sample in pcm.as_chunks::<2>().0 {
        let value = i16::from_le_bytes(*sample) as i32;
        let magnitude = value.abs();
        if magnitude > peak {
            peak = magnitude;
        }
    }
    if peak == 0 {
        -120.0
    } else {
        20.0 * (peak as f32 / 32768.0).log10()
    }
}

fn pcm16_mono_to_wav(pcm: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

async fn send_message<S>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    message: Message,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    sink.send(message)
        .await
        .map_err(|err| io::Error::new(io::ErrorKind::BrokenPipe, err))
}

async fn send_json<S>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    value: &Value,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let text = serde_json::to_string(value)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    send_message(sink, Message::Text(text.into())).await
}

async fn send_error<S>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    code: &str,
    message: &str,
    turn_id: Option<u64>,
    generation: Option<u32>,
    fatal: bool,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut obj = Map::new();
    obj.insert("type".into(), json!("error"));
    obj.insert("code".into(), json!(code));
    obj.insert("message".into(), json!(message));
    if let Some(turn_id) = turn_id {
        obj.insert("turn_id".into(), json!(turn_id));
    }
    if let Some(generation) = generation {
        obj.insert("generation".into(), json!(generation));
    }
    if fatal {
        obj.insert("fatal".into(), json!(true));
    }
    send_json(sink, &Value::Object(obj)).await
}

async fn send_state<S>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    state: &str,
    generation: u32,
    turn_id: Option<u64>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut obj = Map::new();
    obj.insert("type".into(), json!("state"));
    obj.insert("state".into(), json!(state));
    obj.insert("generation".into(), json!(generation));
    if let Some(turn_id) = turn_id {
        obj.insert("turn_id".into(), json!(turn_id));
    }
    send_json(sink, &Value::Object(obj)).await
}

async fn send_output_cancel<S>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    generation: u32,
    fade_ms: u32,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    send_json(
        sink,
        &json!({
            "type": "output.cancel",
            "generation": generation,
            "fade_ms": fade_ms,
        }),
    )
    .await
}

async fn handle_ping<S>(
    sink: &mut SplitSink<WebSocketStream<S>, Message>,
    obj: &Map<String, Value>,
) -> io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut response = Map::new();
    response.insert("type".into(), json!("pong"));
    if let Some(ts) = obj.get("ts") {
        response.insert("ts".into(), ts.clone());
    }
    send_json(sink, &Value::Object(response)).await
}

// Keep PrefixedStream and AsyncWriteExt in scope for tests/compilation.
#[allow(dead_code)]
fn _prefixed_stream_type_check(_: PrefixedStream) {}
