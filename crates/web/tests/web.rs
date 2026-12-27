//! Offline integration tests for the web surface: static assets, health,
//! WebSocket handshake, PTT/WAV/audio framing, cancellation/generation drop,
//! malformed events, limits, and conversation reset.

use futures_util::{SinkExt, StreamExt};
use media_hub_models::stream::{StreamClientConfig, StreamPolicyConfig};
use media_hub_models::{SpeechRequest, SpeechStreamResult};
use media_hub_protocol::surface::{
    SurfaceFrameHeader, SurfaceFrameKind, SurfaceSampleFormat, SURFACE_HEADER_BYTES,
};
use media_hub_protocol::StreamId;
use media_hub_voice::{
    AsrEngine, AsrResult, CancelToken, ChatEngine, ChatResult, SpeechSettings, TtsEngine,
    VoicePipeline,
};
use media_hub_web::attachments::sha256_hex;
use media_hub_web::{
    AttachmentStore, EventSink, PipelineFactory, StreamingAsrConfig, WebConfig, WebRuntime,
};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

#[derive(Default)]
struct FakeAsr {
    text: Mutex<String>,
    wavs: Mutex<Vec<Vec<u8>>>,
}

impl FakeAsr {
    fn new(text: &str) -> Self {
        Self {
            text: Mutex::new(text.to_owned()),
            wavs: Mutex::new(Vec::new()),
        }
    }
}

impl AsrEngine for FakeAsr {
    fn transcribe(&self, wav: &[u8], _filename: &str) -> Result<AsrResult, String> {
        self.wavs.lock().unwrap().push(wav.to_vec());
        Ok(AsrResult {
            text: self.text.lock().unwrap().clone(),
            elapsed_ms: 12.5,
        })
    }
}

struct FakeChat {
    replies: Mutex<Vec<String>>,
    prompts: Mutex<Vec<String>>,
    resets: AtomicUsize,
    generation: AtomicUsize,
    session: Mutex<Option<String>>,
}

impl FakeChat {
    fn new(replies: &[&str]) -> Self {
        Self {
            replies: Mutex::new(replies.iter().map(|r| (*r).to_owned()).collect()),
            prompts: Mutex::new(Vec::new()),
            resets: AtomicUsize::new(0),
            generation: AtomicUsize::new(1),
            session: Mutex::new(None),
        }
    }
}

impl ChatEngine for FakeChat {
    fn chat(&self, prompt: &str) -> Result<ChatResult, String> {
        self.prompts.lock().unwrap().push(prompt.to_owned());
        let text = {
            let mut replies = self.replies.lock().unwrap();
            if replies.is_empty() {
                "Dry reply.".to_owned()
            } else {
                replies.remove(0)
            }
        };
        let session_id = {
            let mut session = self.session.lock().unwrap();
            let id = session.get_or_insert_with(|| {
                format!("ses-test-{}", self.generation.load(Ordering::SeqCst))
            });
            id.clone()
        };
        Ok(ChatResult {
            text,
            elapsed_ms: 42.0,
            cost_usd: Some(0.0003),
            input_tokens: Some(10),
            output_tokens: Some(5),
            session_id: Some(session_id),
        })
    }

    fn reset(&self) {
        self.resets.fetch_add(1, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        *self.session.lock().unwrap() = None;
    }

    fn session_id(&self) -> Option<String> {
        self.session.lock().unwrap().clone()
    }
}

struct TtsGate {
    released: Mutex<bool>,
    condvar: Condvar,
}

impl TtsGate {
    fn new() -> Self {
        Self {
            released: Mutex::new(false),
            condvar: Condvar::new(),
        }
    }

    fn wait(&self) {
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.condvar.wait(released).unwrap();
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.condvar.notify_all();
    }
}

struct FakeTts {
    calls: Mutex<Vec<String>>,
    chunks: Mutex<Vec<Vec<u8>>>,
    gate: Option<Arc<TtsGate>>,
}

impl FakeTts {
    fn new(chunks: &[&[u8]]) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            chunks: Mutex::new(chunks.iter().map(|chunk| chunk.to_vec()).collect()),
            gate: None,
        }
    }

    fn with_gate(chunks: &[&[u8]], gate: Arc<TtsGate>) -> Self {
        Self {
            gate: Some(gate),
            ..Self::new(chunks)
        }
    }
}

impl TtsEngine for FakeTts {
    fn speak(
        &self,
        request: &SpeechRequest,
        cancel: &CancelToken,
        on_chunk: &mut dyn FnMut(&[u8]),
    ) -> Result<SpeechStreamResult, String> {
        self.calls.lock().unwrap().push(request.input.clone());
        if cancel.is_cancelled() {
            return Ok(SpeechStreamResult::default());
        }
        let chunks = self.chunks.lock().unwrap().clone();
        let mut bytes = 0u64;
        for (index, chunk) in chunks.iter().enumerate() {
            on_chunk(chunk);
            bytes += chunk.len() as u64;
            if index == 0 {
                if let Some(gate) = &self.gate {
                    // Deliberately does not observe cancellation after the
                    // gate: the hub must drop stale-generation audio itself.
                    gate.wait();
                }
            }
        }
        Ok(SpeechStreamResult {
            first_chunk_ms: 4.0,
            total_ms: 10.0,
            bytes,
            chunks: chunks.len(),
        })
    }
}

#[derive(Default)]
struct RecordingSink {
    events: Mutex<Vec<(String, Option<String>, Value)>>,
}

impl RecordingSink {
    fn kinds(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(kind, _, _)| kind.clone())
            .collect()
    }
}

impl EventSink for RecordingSink {
    fn record(&self, kind: &str, session_id: Option<&str>, payload: Value) {
        self.events
            .lock()
            .unwrap()
            .push((kind.to_owned(), session_id.map(str::to_owned), payload));
    }
}

struct FakeFactory {
    asr: Arc<FakeAsr>,
    chat: Arc<FakeChat>,
    tts: Arc<FakeTts>,
}

impl PipelineFactory for FakeFactory {
    fn create(&self) -> Result<Arc<VoicePipeline>, String> {
        Ok(Arc::new(VoicePipeline::new(
            self.asr.clone(),
            self.chat.clone(),
            self.tts.clone(),
            SpeechSettings::default(),
        )))
    }
}

struct TestServer {
    addr: SocketAddr,
    shutdown: watch::Sender<bool>,
    task: JoinHandle<()>,
    sink: Arc<RecordingSink>,
    store: Arc<AttachmentStore>,
    _tmp: tempfile::TempDir,
}

impl TestServer {
    async fn stop(self) {
        let _ = self.shutdown.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.task).await;
    }
}

fn web_config(max_input_bytes: usize) -> WebConfig {
    WebConfig {
        enabled: true,
        listen: "127.0.0.1:0".to_owned(),
        surface_id: "web".to_owned(),
        max_input_bytes,
        max_attachment_bytes: 1024 * 1024,
        max_attachment_turn_bytes: 2 * 1024 * 1024,
        max_attachments_per_turn: 4,
        attachment_retention_days: None,
    }
}

async fn start_server_config(
    config: WebConfig,
    asr: Arc<FakeAsr>,
    chat: Arc<FakeChat>,
    tts: Arc<FakeTts>,
) -> TestServer {
    start_server_config_stream(config, asr, chat, tts, None).await
}

async fn start_server_config_stream(
    config: WebConfig,
    asr: Arc<FakeAsr>,
    chat: Arc<FakeChat>,
    tts: Arc<FakeTts>,
    stream_asr: Option<StreamingAsrConfig>,
) -> TestServer {
    let tmp = tempfile::tempdir().unwrap();
    let sink = Arc::new(RecordingSink::default());
    let factory = Arc::new(FakeFactory {
        asr: asr.clone(),
        chat: chat.clone(),
        tts: tts.clone(),
    });
    let store = Arc::new(AttachmentStore::new(tmp.path().join("attachments")));
    let mut runtime =
        WebRuntime::new(config, factory, Some(sink.clone())).with_attachment_store(store.clone());
    if let Some(stream_asr) = stream_asr {
        runtime = runtime.with_stream_asr(stream_asr);
    }
    let runtime = Arc::new(runtime);
    let listener = media_hub_web::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown, rx) = watch::channel(false);
    let runtime_for_task = runtime.clone();
    let task = tokio::spawn(async move {
        media_hub_web::serve(listener, runtime_for_task, rx)
            .await
            .unwrap();
    });
    TestServer {
        addr,
        shutdown,
        task,
        sink,
        store,
        _tmp: tmp,
    }
}

async fn start_server(
    max_input_bytes: usize,
    asr: Arc<FakeAsr>,
    chat: Arc<FakeChat>,
    tts: Arc<FakeTts>,
) -> TestServer {
    start_server_config(web_config(max_input_bytes), asr, chat, tts).await
}

async fn http_request(addr: SocketAddr, method: &str, path: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let text = String::from_utf8_lossy(&buffer).to_string();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .expect("http response separator");
    let status = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    (status, head.to_ascii_lowercase(), body.to_owned())
}

async fn http_request_raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    let mut has_length = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-length") {
            has_length = true;
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !has_length {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
    let mut buffer = Vec::new();
    stream.read_to_end(&mut buffer).await.unwrap();
    let split = buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("http response separator");
    let head = String::from_utf8_lossy(&buffer[..split]).to_string();
    let body = buffer[split + 4..].to_vec();
    let status = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    (status, head.to_ascii_lowercase(), body)
}

fn multipart_body(
    boundary: &str,
    file: &[u8],
    filename: &str,
    mime: &str,
    thumbnail: Option<(&[u8], &str)>,
    fields: &[(&str, &str)],
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file);
    if let Some((thumb, thumb_mime)) = thumbnail {
        body.extend_from_slice(
            format!(
                "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"thumbnail\"; filename=\"thumb.jpg\"\r\nContent-Type: {thumb_mime}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(thumb);
    }
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

type Ws = WebSocketStream<TcpStream>;

async fn ws_connect(addr: SocketAddr) -> Ws {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (ws, _response) = tokio_tungstenite::client_async(format!("ws://{addr}/ws"), stream)
        .await
        .unwrap();
    ws
}

async fn send_json(ws: &mut Ws, value: Value) {
    ws.send(Message::text(value.to_string())).await.unwrap();
}

async fn send_binary(ws: &mut Ws, bytes: Vec<u8>) {
    ws.send(Message::binary(bytes)).await.unwrap();
}

async fn recv_msg(ws: &mut Ws) -> Message {
    tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timed out waiting for ws message")
        .expect("ws stream ended")
        .expect("ws error")
}

async fn recv_json(ws: &mut Ws) -> Value {
    loop {
        match recv_msg(ws).await {
            Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
            Message::Ping(_) | Message::Pong(_) => continue,
            other => panic!("expected JSON text message, got {other:?}"),
        }
    }
}

async fn recv_binary(ws: &mut Ws) -> Vec<u8> {
    loop {
        match recv_msg(ws).await {
            Message::Binary(bytes) => return bytes.to_vec(),
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Text(text) => panic!("expected binary, got text: {}", text.as_str()),
            other => panic!("expected binary, got {other:?}"),
        }
    }
}

fn hello_message(surface_id: &str) -> Value {
    json!({
        "type": "hello",
        "protocol": "mh.surface.v1",
        "surface_id": surface_id,
        "capabilities": {
            "input": {"sample_rate": 24000, "channels": 1, "format": "pcm16"},
            "output": {"sample_rate": 24000, "channels": 1, "format": "pcm16"},
            "codecs": ["pcm16"],
            "full_duplex": false,
        }
    })
}

async fn handshake(ws: &mut Ws) -> Value {
    send_json(ws, hello_message("web")).await;
    let welcome = recv_json(ws).await;
    assert_eq!(welcome["type"], "welcome", "{welcome}");
    welcome
}

fn input_frame(generation: u32, start_frame: u64, payload: &[u8]) -> Vec<u8> {
    let header = SurfaceFrameHeader::new(
        SurfaceFrameKind::Input,
        1,
        24_000,
        StreamId::new(1),
        generation,
        start_frame,
    );
    let mut frame = Vec::with_capacity(SURFACE_HEADER_BYTES + payload.len());
    frame.extend_from_slice(&header.encode());
    frame.extend_from_slice(payload);
    frame
}

fn tone_pcm16(frames: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(frames * 2);
    for index in 0..frames {
        let phase = index as f32 * 0.1;
        let sample = (phase.sin() * 16_000.0) as i16;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn static_assets_healthz_and_attachment_stub() {
    let server = start_server(
        8 * 1024 * 1024,
        Arc::new(FakeAsr::new("unused")),
        Arc::new(FakeChat::new(&["unused"])),
        Arc::new(FakeTts::new(&[&[0, 0]])),
    )
    .await;

    let (status, head, body) = http_request(server.addr, "GET", "/").await;
    assert_eq!(status, 200);
    assert!(head.contains("content-type: text/html"), "{head}");
    assert!(body.contains("Companion"), "{body}");
    assert!(body.contains("manifest.webmanifest"), "{body}");
    assert!(head.contains("content-security-policy"), "{head}");

    let (status, head, body) = http_request(server.addr, "GET", "/app.js").await;
    assert_eq!(status, 200);
    assert!(head.contains("text/javascript"), "{head}");
    assert!(body.contains("class WsTransport"), "{body}");

    let (status, head, body) = http_request(server.addr, "GET", "/audio-worklet.js").await;
    assert_eq!(status, 200);
    assert!(head.contains("text/javascript"), "{head}");
    assert!(body.contains("registerProcessor"), "{body}");

    let (status, _, body) = http_request(server.addr, "GET", "/style.css").await;
    assert_eq!(status, 200);
    assert!(body.contains(".ptt-btn"), "{body}");

    let (status, _, body) = http_request(server.addr, "GET", "/manifest.webmanifest").await;
    assert_eq!(status, 200);
    let manifest: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(manifest["display"], "standalone");
    assert_eq!(manifest["name"], "Companion");

    let (status, head, body) = http_request(server.addr, "GET", "/icon.svg").await;
    assert_eq!(status, 200);
    assert!(head.contains("image/svg+xml"), "{head}");
    assert!(body.contains("<svg"), "{body}");

    let (status, head, _) = http_request(server.addr, "GET", "/icon-192.png").await;
    assert_eq!(status, 200);
    assert!(head.contains("image/png"), "{head}");

    let (status, _, body) = http_request(server.addr, "GET", "/healthz").await;
    assert_eq!(status, 200);
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["surface_id"], "web");
    assert_eq!(health["protocol"], "mh.surface.v1");

    let (status, _, body) = http_request(server.addr, "POST", "/api/attachments").await;
    assert_eq!(status, 400);
    let empty_upload: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(empty_upload["error"], "empty_file");

    let (status, _, body) = http_request(server.addr, "GET", "/missing.js").await;
    assert_eq!(status, 404);
    assert!(body.contains("not_found"), "{body}");

    let (status, _, body) = http_request(server.addr, "GET", "/ws").await;
    assert_eq!(status, 426);
    assert!(body.contains("upgrade_required"), "{body}");

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_hello_and_text_turn_streams_reply_and_audio() {
    let asr = Arc::new(FakeAsr::new("unused"));
    let chat = Arc::new(FakeChat::new(&["Hello there."]));
    let tts = Arc::new(FakeTts::new(&[&[1, 2, 3, 4], &[5, 6, 7, 8]]));
    let server = start_server(8 * 1024 * 1024, asr.clone(), chat.clone(), tts.clone()).await;

    let mut ws = ws_connect(server.addr).await;
    let welcome = handshake(&mut ws).await;
    assert_eq!(welcome["protocol"], "mh.surface.v1");
    assert_eq!(welcome["surface_id"], "web");
    assert_eq!(welcome["codec"], "pcm16");
    assert_eq!(welcome["streams"]["input"], 1);
    assert_eq!(welcome["streams"]["output"], 2);
    assert_eq!(welcome["input"]["sample_rate"], 24_000);
    assert_eq!(welcome["output"]["channels"], 1);
    assert!(welcome["session_id"].as_str().unwrap().starts_with('w'));

    send_json(&mut ws, json!({"type": "text.send", "text": "hi"})).await;

    let thinking = recv_json(&mut ws).await;
    assert_eq!(thinking["type"], "state");
    assert_eq!(thinking["state"], "thinking");
    assert_eq!(thinking["turn_id"], 1);
    let generation = thinking["generation"].as_u64().unwrap() as u32;
    assert_eq!(generation, 1);

    let transcript = recv_json(&mut ws).await;
    assert_eq!(transcript["type"], "transcript");
    assert_eq!(transcript["turn_id"], 1);
    assert_eq!(transcript["text"], "hi");
    assert_eq!(transcript["final"], true);
    assert_eq!(transcript["source"], "text");
    assert_eq!(transcript["asr_ms"], 0.0);

    let response = recv_json(&mut ws).await;
    assert_eq!(response["type"], "response.text");
    assert_eq!(response["turn_id"], 1);
    assert_eq!(response["generation"], generation);
    assert_eq!(response["text"], "Hello there.");
    assert_eq!(response["final"], true);
    assert_eq!(response["held"], false);
    assert!(response.get("offer").is_none());

    let timing = recv_json(&mut ws).await;
    assert_eq!(timing["type"], "turn.timing");
    assert_eq!(timing["turn_id"], 1);
    assert_eq!(timing["generation"], generation);
    assert_eq!(timing["chat_ms"], 42.0);
    assert_eq!(timing["asr_ms"], 0.0);
    assert_eq!(timing["gate"], "speak");
    assert_eq!(timing["phrases"], 1);
    assert_eq!(timing["cost_usd"], 0.0003);
    assert_eq!(timing["session_id"], "ses-test-1");
    assert_eq!(timing["final"], false);
    assert!(timing.get("tts_ttfa_ms").is_none());

    let speaking = recv_json(&mut ws).await;
    assert_eq!(speaking["type"], "state");
    assert_eq!(speaking["state"], "speaking");
    assert_eq!(speaking["generation"], generation);
    assert_eq!(speaking["turn_id"], 1);

    let first = recv_binary(&mut ws).await;
    assert!(first.len() > SURFACE_HEADER_BYTES);
    let header = SurfaceFrameHeader::decode(&first).unwrap();
    assert_eq!(header.kind, SurfaceFrameKind::Output);
    assert_eq!(header.format, SurfaceSampleFormat::Pcm16Le);
    assert_eq!(header.channels, 1);
    assert_eq!(header.sample_rate, 24_000);
    assert_eq!(header.stream_id, StreamId::new(2));
    assert_eq!(header.generation, generation);
    assert_eq!(header.start_frame, 0);
    assert_eq!(&first[SURFACE_HEADER_BYTES..], &[1, 2, 3, 4]);

    let second = recv_binary(&mut ws).await;
    let header = SurfaceFrameHeader::decode(&second).unwrap();
    assert_eq!(header.start_frame, 4);
    assert_eq!(&second[SURFACE_HEADER_BYTES..], &[5, 6, 7, 8]);

    let final_timing = recv_json(&mut ws).await;
    assert_eq!(final_timing["type"], "turn.timing");
    assert_eq!(final_timing["turn_id"], 1);
    assert_eq!(final_timing["final"], true);
    assert!(final_timing["tts_ttfa_ms"].as_f64().is_some());
    assert!(final_timing["end_to_first_audio_ms"].as_f64().is_some());
    assert!(final_timing["tts_total_ms"].as_f64().is_some());
    assert!(final_timing["playback_ms"].as_f64().is_some());
    assert_eq!(final_timing["gate"], "speak");
    assert_eq!(final_timing["phrases"], 1);

    // Still speaking until the client reports playback.done.
    assert_eq!(chat.prompts.lock().unwrap().as_slice(), ["hi"]);
    assert_eq!(tts.calls.lock().unwrap().as_slice(), ["Hello there."]);
    send_json(
        &mut ws,
        json!({"type": "playback.done", "generation": generation, "frames_played": 4}),
    )
    .await;
    let idle = recv_json(&mut ws).await;
    assert_eq!(idle["type"], "state");
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["generation"], generation);

    let kinds = server.sink.kinds();
    for expected in [
        "web.session.open",
        "web.turn",
        "web.transcript",
        "web.response",
        "web.turn.timing",
        "web.playback.done",
    ] {
        assert!(
            kinds.iter().any(|kind| kind == expected),
            "{expected} in {kinds:?}"
        );
    }

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_ptt_binary_turn_assembles_wav_and_streams_audio() {
    let asr = Arc::new(FakeAsr::new("spoken hello"));
    let chat = Arc::new(FakeChat::new(&["Spoken reply."]));
    let tts = Arc::new(FakeTts::new(&[&[9, 10, 11, 12]]));
    let server = start_server(8 * 1024 * 1024, asr.clone(), chat.clone(), tts.clone()).await;

    let mut ws = ws_connect(server.addr).await;
    handshake(&mut ws).await;

    send_json(&mut ws, json!({"type": "ptt.down"})).await;
    let listening = recv_json(&mut ws).await;
    assert_eq!(listening["type"], "state");
    assert_eq!(listening["state"], "listening");
    assert_eq!(listening["turn_id"], 1);
    let generation = listening["generation"].as_u64().unwrap() as u32;

    // 200 ms of tone split across two frames; start_frame is the 48 kHz hub
    // timeline position (24 kHz frames * 2).
    let pcm = tone_pcm16(4_800);
    let (part_a, part_b) = pcm.split_at(4_800);
    send_binary(&mut ws, input_frame(generation, 0, part_a)).await;
    send_binary(&mut ws, input_frame(generation, 4_800, part_b)).await;
    send_json(&mut ws, json!({"type": "ptt.up"})).await;

    let thinking = recv_json(&mut ws).await;
    assert_eq!(thinking["type"], "state");
    assert_eq!(thinking["state"], "thinking");
    assert_eq!(thinking["generation"], generation);
    assert_eq!(thinking["turn_id"], 1);

    let transcript = recv_json(&mut ws).await;
    assert_eq!(transcript["type"], "transcript");
    assert_eq!(transcript["text"], "spoken hello");
    assert_eq!(transcript["source"], "asr");
    assert_eq!(transcript["asr_ms"], 12.5);

    let response = recv_json(&mut ws).await;
    assert_eq!(response["type"], "response.text");
    assert_eq!(response["text"], "Spoken reply.");

    let timing = recv_json(&mut ws).await;
    assert_eq!(timing["type"], "turn.timing");
    assert_eq!(timing["final"], false);

    let speaking = recv_json(&mut ws).await;
    assert_eq!(speaking["type"], "state");
    assert_eq!(speaking["state"], "speaking");

    let audio = recv_binary(&mut ws).await;
    let header = SurfaceFrameHeader::decode(&audio).unwrap();
    assert_eq!(header.kind, SurfaceFrameKind::Output);
    assert_eq!(header.generation, generation);
    assert_eq!(header.start_frame, 0);
    assert_eq!(&audio[SURFACE_HEADER_BYTES..], &[9, 10, 11, 12]);

    let final_timing = recv_json(&mut ws).await;
    assert_eq!(final_timing["type"], "turn.timing");
    assert_eq!(final_timing["final"], true);

    send_json(
        &mut ws,
        json!({"type": "playback.done", "generation": generation, "frames_played": 2}),
    )
    .await;
    let idle = recv_json(&mut ws).await;
    assert_eq!(idle["state"], "idle");

    {
        let wavs = asr.wavs.lock().unwrap();
        assert_eq!(wavs.len(), 1);
        let wav = &wavs[0];
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24_000);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 9_600);
        assert_eq!(&wav[44..], &pcm[..]);
        assert_eq!(chat.prompts.lock().unwrap().as_slice(), ["spoken hello"]);
        assert_eq!(tts.calls.lock().unwrap().as_slice(), ["Spoken reply."]);
    }

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_interrupt_cancels_speaking_and_ignores_stale_audio() {
    let gate = Arc::new(TtsGate::new());
    let asr = Arc::new(FakeAsr::new("unused"));
    let chat = Arc::new(FakeChat::new(&["Long reply."]));
    let tts = Arc::new(FakeTts::with_gate(
        &[&[1, 2], &[3, 4], &[5, 6]],
        gate.clone(),
    ));
    let server = start_server(8 * 1024 * 1024, asr, chat, tts).await;

    let mut ws = ws_connect(server.addr).await;
    handshake(&mut ws).await;
    send_json(&mut ws, json!({"type": "text.send", "text": "go"})).await;

    assert_eq!(recv_json(&mut ws).await["state"], "thinking");
    assert_eq!(recv_json(&mut ws).await["type"], "transcript");
    assert_eq!(recv_json(&mut ws).await["type"], "response.text");
    assert_eq!(recv_json(&mut ws).await["type"], "turn.timing");
    let speaking = recv_json(&mut ws).await;
    assert_eq!(speaking["state"], "speaking");
    let old_generation = speaking["generation"].as_u64().unwrap() as u32;

    let first = recv_binary(&mut ws).await;
    let header = SurfaceFrameHeader::decode(&first).unwrap();
    assert_eq!(header.generation, old_generation);
    assert_eq!(&first[SURFACE_HEADER_BYTES..], &[1, 2]);

    // Interrupt while the TTS worker is blocked mid-stream.
    send_json(&mut ws, json!({"type": "interrupt"})).await;
    let cancel = recv_json(&mut ws).await;
    assert_eq!(cancel["type"], "output.cancel");
    assert_eq!(cancel["generation"], old_generation);
    assert_eq!(cancel["fade_ms"], 50);
    let idle = recv_json(&mut ws).await;
    assert_eq!(idle["type"], "state");
    assert_eq!(idle["state"], "idle");
    let new_generation = idle["generation"].as_u64().unwrap() as u32;
    assert_eq!(new_generation, old_generation + 1);

    // Release the worker; its remaining audio/events carry the old
    // generation and must be dropped.
    gate.release();
    let stale = tokio::time::timeout(Duration::from_millis(300), ws.next()).await;
    assert!(
        stale.is_err(),
        "stale worker event should be ignored, got {stale:?}"
    );

    {
        let events = server.sink.events.lock().unwrap();
        assert!(events.iter().any(|(kind, _, payload)| {
            kind == "web.output.cancel" && payload["generation"] == old_generation
        }));
    }

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_malformed_events_limits_new_and_handshake_errors() {
    let asr = Arc::new(FakeAsr::new("unused"));
    let chat = Arc::new(FakeChat::new(&["First reply.", "Second reply."]));
    let tts = Arc::new(FakeTts::new(&[&[1, 2]]));
    let server = start_server(4_800, asr, chat.clone(), tts).await;

    let mut ws = ws_connect(server.addr).await;
    // Invalid JSON and pre-hello events produce errors without closing.
    ws.send(Message::text("not json")).await.unwrap();
    let err = recv_json(&mut ws).await;
    assert_eq!(err["type"], "error");
    assert_eq!(err["code"], "bad_json");

    send_json(&mut ws, json!({"type": "ptt.down"})).await;
    let err = recv_json(&mut ws).await;
    assert_eq!(err["code"], "hello_required");

    handshake(&mut ws).await;
    send_json(
        &mut ws,
        json!({"type": "hello", "protocol": "mh.surface.v1", "surface_id": "web"}),
    )
    .await;
    assert_eq!(recv_json(&mut ws).await["code"], "already_hello");

    send_json(&mut ws, json!({"type": "ping", "ts": 123})).await;
    let pong = recv_json(&mut ws).await;
    assert_eq!(pong["type"], "pong");
    assert_eq!(pong["ts"], 123);

    send_json(&mut ws, json!({"type": "bogus.event"})).await;
    assert_eq!(recv_json(&mut ws).await["code"], "unknown_event");

    send_json(&mut ws, json!({"type": "text.send", "text": "  "})).await;
    assert_eq!(recv_json(&mut ws).await["code"], "empty_text");

    // PTT input over the configured max_input_bytes: error + idle.
    send_json(&mut ws, json!({"type": "ptt.down"})).await;
    let listening = recv_json(&mut ws).await;
    let generation = listening["generation"].as_u64().unwrap() as u32;
    let big = vec![1u8; 4_802];
    send_binary(&mut ws, input_frame(generation, 0, &big)).await;
    let err = recv_json(&mut ws).await;
    assert_eq!(err["code"], "input_too_large");
    let idle = recv_json(&mut ws).await;
    assert_eq!(idle["type"], "state");
    assert_eq!(idle["state"], "idle");

    // Too-short recording.
    send_json(&mut ws, json!({"type": "ptt.down"})).await;
    let listening = recv_json(&mut ws).await;
    assert_eq!(listening["state"], "listening");
    send_json(&mut ws, json!({"type": "ptt.up"})).await;
    let err = recv_json(&mut ws).await;
    assert_eq!(err["code"], "too_short");
    assert_eq!(recv_json(&mut ws).await["state"], "idle");

    // Silence detection.
    send_json(&mut ws, json!({"type": "ptt.down"})).await;
    let listening = recv_json(&mut ws).await;
    let generation = listening["generation"].as_u64().unwrap() as u32;
    let silence = vec![0u8; 1_200];
    send_binary(&mut ws, input_frame(generation, 0, &silence)).await;
    send_json(&mut ws, json!({"type": "ptt.up"})).await;
    let err = recv_json(&mut ws).await;
    assert_eq!(err["code"], "silence");
    assert_eq!(recv_json(&mut ws).await["state"], "idle");

    // A successful text turn, then `new` resets the pipeline/chat session.
    send_json(
        &mut ws,
        json!({"type": "text.send", "text": "remember this"}),
    )
    .await;
    // state thinking + transcript + response + timing + speaking + binary + final timing
    let mut saw_reply = false;
    loop {
        match recv_msg(&mut ws).await {
            Message::Binary(_) => {}
            Message::Text(text) => {
                let value: Value = serde_json::from_str(text.as_str()).unwrap();
                if value["type"] == "response.text" {
                    assert_eq!(value["text"], "First reply.");
                    saw_reply = true;
                }
                if value["type"] == "turn.timing" && value["final"] == true {
                    let generation = value["generation"].as_u64().unwrap() as u32;
                    send_json(
                        &mut ws,
                        json!({"type": "playback.done", "generation": generation, "frames_played": 1}),
                    )
                    .await;
                    break;
                }
            }
            other => panic!("unexpected message {other:?}"),
        }
    }
    assert!(saw_reply);
    let idle = recv_json(&mut ws).await;
    assert_eq!(idle["state"], "idle");
    let generation_before = idle["generation"].as_u64().unwrap() as u32;

    send_json(&mut ws, json!({"type": "new"})).await;
    let reset = recv_json(&mut ws).await;
    assert_eq!(reset["type"], "state");
    assert_eq!(reset["state"], "idle");
    assert_eq!(reset["generation"], generation_before + 1);
    assert_eq!(chat.resets.load(Ordering::SeqCst), 1);

    // Second turn after reset uses the new chat session.
    send_json(&mut ws, json!({"type": "text.send", "text": "again"})).await;
    assert_eq!(recv_json(&mut ws).await["state"], "thinking");
    assert_eq!(recv_json(&mut ws).await["type"], "transcript");
    let response = recv_json(&mut ws).await;
    assert_eq!(response["text"], "Second reply.");

    // Handshake validation on fresh connections.
    let mut bad_surface = ws_connect(server.addr).await;
    send_json(&mut bad_surface, hello_message("other")).await;
    let err = recv_json(&mut bad_surface).await;
    assert_eq!(err["code"], "surface_mismatch");
    assert_eq!(err["fatal"], true);

    let mut bad_codec = ws_connect(server.addr).await;
    send_json(
        &mut bad_codec,
        json!({
            "type": "hello",
            "protocol": "mh.surface.v1",
            "surface_id": "web",
            "capabilities": {"codecs": ["opus"]}
        }),
    )
    .await;
    let err = recv_json(&mut bad_codec).await;
    assert_eq!(err["code"], "codec_unsupported");
    assert_eq!(err["fatal"], true);

    server.stop().await;
}

async fn upload_raw(addr: SocketAddr, mime: &str, filename: &str, body: &[u8]) -> Value {
    let (status, head, response) = http_request_raw(
        addr,
        "POST",
        "/api/attachments",
        &[("Content-Type", mime), ("X-Filename", filename)],
        body,
    )
    .await;
    assert_eq!(
        status,
        201,
        "upload failed: {head} {}",
        String::from_utf8_lossy(&response)
    );
    serde_json::from_slice(&response).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_attachment_upload_store_serving_and_validation() {
    let mut config = web_config(8 * 1024 * 1024);
    config.max_attachment_bytes = 64;
    config.max_attachment_turn_bytes = 128;
    config.max_attachments_per_turn = 2;
    let server = start_server_config(
        config,
        Arc::new(FakeAsr::new("unused")),
        Arc::new(FakeChat::new(&["unused"])),
        Arc::new(FakeTts::new(&[&[0, 0]])),
    )
    .await;

    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(b"fake-png-image-bytes");
    let thumb = b"\xff\xd8\xffthumb-jpeg";
    let boundary = "----media-hub-test";
    let body = multipart_body(
        boundary,
        &png,
        "photo.png",
        "image/png",
        Some((thumb, "image/jpeg")),
        &[("width", "640"), ("height", "480"), ("source", "camera")],
    );
    let content_type = format!("multipart/form-data; boundary={boundary}");
    let (status, head, response) = http_request_raw(
        server.addr,
        "POST",
        "/api/attachments",
        &[("Content-Type", content_type.as_str())],
        &body,
    )
    .await;
    assert_eq!(status, 201, "{head} {}", String::from_utf8_lossy(&response));
    let info: Value = serde_json::from_slice(&response).unwrap();
    let id = sha256_hex(&png);
    assert_eq!(info["id"], id);
    assert_eq!(info["sha256"], id);
    assert_eq!(info["kind"], "image");
    assert_eq!(info["mime"], "image/png");
    assert_eq!(info["size"], png.len());
    assert_eq!(info["filename"], "photo.png");
    assert_eq!(info["source"], "camera");
    assert_eq!(info["width"], 640);
    assert_eq!(info["height"], 480);
    assert_eq!(info["url"], format!("/api/attachments/{id}"));
    assert_eq!(
        info["thumbnail_url"],
        format!("/api/attachments/{id}/thumbnail")
    );
    assert!(server.store.root().join(&id).join("metadata.json").exists());
    let resolved = server.store.resolve(&id).unwrap().unwrap();
    assert_eq!(resolved.bytes, png);
    assert_eq!(resolved.thumbnail.as_deref(), Some(thumb.as_slice()));

    // Original bytes, metadata, and thumbnail are served from the same origin.
    let (status, head, body) =
        http_request_raw(server.addr, "GET", info["url"].as_str().unwrap(), &[], &[]).await;
    assert_eq!(status, 200);
    assert!(head.contains("content-type: image/png"), "{head}");
    assert_eq!(body, png);
    let (status, _, body) = http_request_raw(
        server.addr,
        "GET",
        &format!("/api/attachments/{id}/metadata"),
        &[],
        &[],
    )
    .await;
    assert_eq!(status, 200);
    let metadata: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(metadata["id"], id);
    assert_eq!(metadata["width"], 640);
    let (status, head, body) = http_request_raw(
        server.addr,
        "GET",
        info["thumbnail_url"].as_str().unwrap(),
        &[],
        &[],
    )
    .await;
    assert_eq!(status, 200);
    assert!(head.contains("content-type: image/jpeg"), "{head}");
    assert_eq!(body, thumb);
    let (status, _, body) = http_request_raw(
        server.addr,
        "GET",
        "/api/attachments/not-a-valid-id",
        &[],
        &[],
    )
    .await;
    assert_eq!(status, 404);
    assert!(String::from_utf8_lossy(&body).contains("not_found"));

    // Raw upload with Content-Type + X-Filename (audio WAV) and dedup.
    let wav = b"RIFF\0\0\0\0WAVEfmt fake-audio-clip-data";
    let audio_info = upload_raw(server.addr, "audio/wav", "clip.wav", wav).await;
    assert_eq!(audio_info["kind"], "audio");
    assert_eq!(audio_info["mime"], "audio/wav");
    assert_eq!(audio_info["filename"], "clip.wav");
    assert!(audio_info.get("thumbnail_url").is_none());
    let audio_again = upload_raw(server.addr, "audio/wav", "clip.wav", wav).await;
    assert_eq!(audio_again["id"], audio_info["id"]);
    assert_eq!(server.store.list().unwrap().len(), 2);

    // Unsupported MIME, oversize, and missing multipart file part.
    let (status, _, response) = http_request_raw(
        server.addr,
        "POST",
        "/api/attachments",
        &[("Content-Type", "application/pdf")],
        b"%PDF fake",
    )
    .await;
    assert_eq!(status, 415);
    assert!(String::from_utf8_lossy(&response).contains("unsupported_media_type"));

    let oversize = vec![7u8; 65];
    let (status, _, response) = http_request_raw(
        server.addr,
        "POST",
        "/api/attachments",
        &[("Content-Type", "image/png"), ("X-Filename", "big.png")],
        &oversize,
    )
    .await;
    assert_eq!(status, 413);
    assert!(String::from_utf8_lossy(&response).contains("too_large"));

    let missing = format!("--{boundary}--\r\n");
    let (status, _, response) = http_request_raw(
        server.addr,
        "POST",
        "/api/attachments",
        &[("Content-Type", content_type.as_str())],
        missing.as_bytes(),
    )
    .await;
    assert_eq!(status, 400);
    assert!(String::from_utf8_lossy(&response).contains("missing_file"));

    // Content-Length is required for uploads.
    let mut raw = TcpStream::connect(server.addr).await.unwrap();
    raw.write_all(
        b"POST /api/attachments HTTP/1.1\r\nHost: localhost\r\nContent-Type: audio/wav\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    let mut response = Vec::new();
    raw.read_to_end(&mut response).await.unwrap();
    let text = String::from_utf8_lossy(&response);
    assert!(text.starts_with("HTTP/1.1 411"), "{text}");
    assert!(text.contains("length_required"), "{text}");

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_turns_reference_uploaded_attachments_and_validate_limits() {
    let mut config = web_config(8 * 1024 * 1024);
    config.max_attachment_bytes = 128;
    config.max_attachment_turn_bytes = 160;
    config.max_attachments_per_turn = 2;
    let asr = Arc::new(FakeAsr::new("describe it"));
    let chat = Arc::new(FakeChat::new(&["Nice picture.", "Second reply."]));
    let tts = Arc::new(FakeTts::new(&[&[1, 2]]));
    let server = start_server_config(config, asr.clone(), chat.clone(), tts.clone()).await;

    let mut small_png = b"\x89PNG\r\n\x1a\n".to_vec();
    small_png.extend_from_slice(&[1u8; 32]);
    let mut small_wav = b"RIFF\0\0\0\0WAVE".to_vec();
    small_wav.extend_from_slice(&[2u8; 32]);
    let mut big_png = b"\x89PNG\r\n\x1a\n".to_vec();
    big_png.extend_from_slice(&[3u8; 92]);
    let mut big_wav = b"RIFF\0\0\0\0WAVE".to_vec();
    big_wav.extend_from_slice(&[4u8; 92]);
    let info_image = upload_raw(server.addr, "image/png", "pic.png", &small_png).await;
    let info_audio = upload_raw(server.addr, "audio/wav", "clip.wav", &small_wav).await;
    let info_big_image = upload_raw(server.addr, "image/png", "big.png", &big_png).await;
    let info_big_audio = upload_raw(server.addr, "audio/wav", "big.wav", &big_wav).await;
    let image_id = info_image["id"].as_str().unwrap().to_owned();
    let audio_id = info_audio["id"].as_str().unwrap().to_owned();
    let big_image_id = info_big_image["id"].as_str().unwrap().to_owned();
    let big_audio_id = info_big_audio["id"].as_str().unwrap().to_owned();

    let mut ws = ws_connect(server.addr).await;
    handshake(&mut ws).await;

    // Voice turn: attachments on ptt.down are echoed in attachment.added and
    // carried on the transcript/user turn.
    send_json(
        &mut ws,
        json!({"type": "ptt.down", "attachments": [image_id]}),
    )
    .await;
    let listening = recv_json(&mut ws).await;
    assert_eq!(listening["type"], "state");
    assert_eq!(listening["state"], "listening");
    assert_eq!(listening["turn_id"], 1);
    let generation = listening["generation"].as_u64().unwrap() as u32;
    let added = recv_json(&mut ws).await;
    assert_eq!(added["type"], "attachment.added");
    assert_eq!(added["turn_id"], 1);
    assert_eq!(added["generation"], generation);
    assert_eq!(added["attachments"][0]["id"], image_id);
    assert_eq!(added["attachments"][0]["kind"], "image");

    let pcm = tone_pcm16(4_800);
    send_binary(&mut ws, input_frame(generation, 0, &pcm)).await;
    send_json(&mut ws, json!({"type": "ptt.up"})).await;
    assert_eq!(recv_json(&mut ws).await["state"], "thinking");
    let transcript = recv_json(&mut ws).await;
    assert_eq!(transcript["type"], "transcript");
    assert_eq!(transcript["text"], "describe it");
    assert_eq!(transcript["attachments"][0]["id"], image_id);
    assert_eq!(transcript["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(recv_json(&mut ws).await["type"], "response.text");
    assert_eq!(recv_json(&mut ws).await["type"], "turn.timing");
    assert_eq!(recv_json(&mut ws).await["state"], "speaking");
    let audio = recv_binary(&mut ws).await;
    assert_eq!(
        SurfaceFrameHeader::decode(&audio).unwrap().generation,
        generation
    );
    let final_timing = recv_json(&mut ws).await;
    assert_eq!(final_timing["type"], "turn.timing");
    assert_eq!(final_timing["final"], true);
    send_json(
        &mut ws,
        json!({"type": "playback.done", "generation": generation, "frames_played": 1}),
    )
    .await;
    assert_eq!(recv_json(&mut ws).await["state"], "idle");

    // Typed turn with two attachments (one object form, one id form).
    send_json(
        &mut ws,
        json!({
            "type": "text.send",
            "text": "look at these",
            "attachments": [{"id": audio_id}, image_id]
        }),
    )
    .await;
    let thinking = recv_json(&mut ws).await;
    assert_eq!(thinking["type"], "state");
    assert_eq!(thinking["state"], "thinking");
    assert_eq!(thinking["turn_id"], 2);
    let added = recv_json(&mut ws).await;
    assert_eq!(added["type"], "attachment.added");
    assert_eq!(added["turn_id"], 2);
    assert_eq!(added["attachments"].as_array().unwrap().len(), 2);
    assert_eq!(added["attachments"][0]["id"], audio_id);
    assert_eq!(added["attachments"][1]["id"], image_id);
    let transcript = recv_json(&mut ws).await;
    assert_eq!(transcript["type"], "transcript");
    assert_eq!(transcript["source"], "text");
    assert_eq!(transcript["text"], "look at these");
    assert_eq!(transcript["attachments"].as_array().unwrap().len(), 2);
    assert_eq!(recv_json(&mut ws).await["type"], "response.text");
    assert_eq!(recv_json(&mut ws).await["type"], "turn.timing");
    let speaking = recv_json(&mut ws).await;
    assert_eq!(speaking["state"], "speaking");
    let generation2 = speaking["generation"].as_u64().unwrap() as u32;
    let _audio = recv_binary(&mut ws).await;
    let final2 = recv_json(&mut ws).await;
    assert_eq!(final2["final"], true);
    send_json(
        &mut ws,
        json!({"type": "playback.done", "generation": generation2, "frames_played": 1}),
    )
    .await;
    assert_eq!(recv_json(&mut ws).await["state"], "idle");

    // Invalid / too many / over-budget attachment lists are rejected before
    // starting a turn.
    send_json(
        &mut ws,
        json!({
            "type": "text.send",
            "text": "bad",
            "attachments": ["0000000000000000000000000000000000000000000000000000000000000000"]
        }),
    )
    .await;
    assert_eq!(recv_json(&mut ws).await["code"], "attachment_not_found");

    send_json(
        &mut ws,
        json!({
            "type": "text.send",
            "text": "too many",
            "attachments": [image_id, audio_id, image_id]
        }),
    )
    .await;
    assert_eq!(recv_json(&mut ws).await["code"], "too_many_attachments");

    send_json(
        &mut ws,
        json!({
            "type": "text.send",
            "text": "too big in total",
            "attachments": [big_image_id, big_audio_id]
        }),
    )
    .await;
    assert_eq!(recv_json(&mut ws).await["code"], "attachments_too_large");

    send_json(
        &mut ws,
        json!({
            "type": "ptt.down",
            "attachments": ["0000000000000000000000000000000000000000000000000000000000000000"]
        }),
    )
    .await;
    assert_eq!(recv_json(&mut ws).await["code"], "attachment_not_found");

    {
        let events = server.sink.events.lock().unwrap();
        let attachment_events: Vec<_> = events
            .iter()
            .filter(|(kind, _, _)| kind == "attachment.added")
            .collect();
        assert_eq!(attachment_events.len(), 2);
        let transcript_event = events
            .iter()
            .find(|(kind, _, payload)| {
                kind == "web.transcript"
                    && payload["turn_id"] == 1
                    && payload["attachment_ids"][0] == image_id
            })
            .expect("web.transcript records attachment_ids for the voice turn");
        assert_eq!(
            transcript_event.2["attachment_ids"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let turn_event = events
            .iter()
            .find(|(kind, _, payload)| {
                kind == "web.turn" && payload["turn_id"] == 2 && payload["input"] == "text"
            })
            .expect("web.turn records attachment_ids for the text turn");
        assert_eq!(turn_event.2["attachment_ids"].as_array().unwrap().len(), 2);
    }

    server.stop().await;
}

#[derive(Default)]
struct FakeStreamStats {
    open_model: Mutex<Option<String>>,
    audio_frames: AtomicU64,
    acks: AtomicU64,
}

#[derive(Clone, Copy)]
enum FakeStreamMode {
    TurnComplete,
    ErrorThenIdle,
}

fn stream_ws_connect(addr: SocketAddr) -> StreamClientConfig {
    StreamClientConfig {
        endpoint: format!("ws://{addr}/v1/stream"),
        model: "fixture".to_owned(),
        ..StreamClientConfig::default()
    }
}

fn stream_policy(action_delay_ms: u64) -> StreamPolicyConfig {
    StreamPolicyConfig {
        action_delay_ms,
        ..StreamPolicyConfig::default()
    }
}

async fn spawn_fake_stream_server(
    mode: FakeStreamMode,
) -> (SocketAddr, Arc<FakeStreamStats>, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stats = Arc::new(FakeStreamStats::default());
    let stats_for_task = stats.clone();
    let task = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let open = match ws.next().await.unwrap().unwrap() {
            Message::Text(text) => serde_json::from_str::<Value>(text.as_str()).unwrap(),
            other => panic!("expected stream.open, got {other:?}"),
        };
        *stats_for_task.open_model.lock().unwrap() = open["model"].as_str().map(str::to_owned);
        send_json(
            &mut ws,
            json!({
                "type": "opened",
                "protocol": "loom.stream.v1",
                "stream_id": "s-fake",
                "request_id": open["request_id"],
                "model": "fixture",
                "outputs": ["transcript", "activity", "observation"],
                "stream_geometry": {"sample_rate": 16000, "channels": 1, "format": "pcm16le"},
                "limits": {"max_input_frames": 655360, "input_credit_frames": 16000, "max_unacked_events": 64}
            }),
        )
        .await;
        send_json(&mut ws, json!({"type": "input.credit", "frames": 16000})).await;
        let mut sent = false;
        loop {
            let Some(message) = ws.next().await else {
                break;
            };
            let Ok(message) = message else {
                break;
            };
            match message {
                Message::Binary(bytes) => {
                    assert!(bytes.len() > 16);
                    assert_eq!(&bytes[..4], &[1, 1, 1, 1]);
                    assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 16000);
                    let frames = (bytes.len() - 16) as u64 / 2;
                    stats_for_task
                        .audio_frames
                        .fetch_add(frames, Ordering::SeqCst);
                    send_json(&mut ws, json!({"type": "input.credit", "frames": frames})).await;
                    if !sent {
                        sent = true;
                        match mode {
                            FakeStreamMode::TurnComplete => {
                                send_json(
                                    &mut ws,
                                    json!({"type": "transcript", "seq": 1, "segment_id": 0, "revision": 1, "final": false, "text": "stream partial must not surface", "begin_frame": 0, "end_frame": frames}),
                                )
                                .await;
                                send_json(
                                    &mut ws,
                                    json!({"type": "activity", "seq": 2, "begin_frame": 0, "end_frame": frames, "speech_probability": 0.9}),
                                )
                                .await;
                                send_json(
                                    &mut ws,
                                    json!({"type": "observation", "seq": 3, "name": "turn_complete", "value": 0.95, "frame": frames, "window": {"begin_frame": 0, "end_frame": frames}}),
                                )
                                .await;
                            }
                            FakeStreamMode::ErrorThenIdle => {
                                send_json(
                                    &mut ws,
                                    json!({"type": "error", "code": "source_error", "message": "synthetic stream failure", "retryable": false}),
                                )
                                .await;
                            }
                        }
                    }
                }
                Message::Text(text) => {
                    let value: Value = serde_json::from_str(text.as_str()).unwrap();
                    if value["type"] == "events.ack" {
                        if let Some(seq) = value["up_to_seq"].as_u64() {
                            stats_for_task.acks.fetch_max(seq, Ordering::SeqCst);
                        }
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });
    (addr, stats, task)
}

async fn wait_for_event(sink: &Arc<RecordingSink>, kind: &str, timeout: Duration) -> Value {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(payload) = sink
            .events
            .lock()
            .unwrap()
            .iter()
            .find(|(event_kind, _, _)| event_kind == kind)
            .map(|(_, _, payload)| payload.clone())
        {
            return payload;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for event '{kind}'");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_streaming_policy_commit_uses_final_asr_without_partial_captions() {
    let (stream_addr, stream_stats, stream_task) =
        spawn_fake_stream_server(FakeStreamMode::TurnComplete).await;
    let asr = Arc::new(FakeAsr::new("final granite transcript"));
    let chat = Arc::new(FakeChat::new(&["Streaming reply."]));
    let tts = Arc::new(FakeTts::new(&[&[1, 2, 3, 4]]));
    let stream_asr = StreamingAsrConfig {
        client: stream_ws_connect(stream_addr),
        policy: stream_policy(100),
    };
    let server = start_server_config_stream(
        web_config(8 * 1024 * 1024),
        asr.clone(),
        chat.clone(),
        tts.clone(),
        Some(stream_asr),
    )
    .await;

    let mut ws = ws_connect(server.addr).await;
    handshake(&mut ws).await;
    send_json(&mut ws, json!({"type": "ptt.down"})).await;
    let listening = recv_json(&mut ws).await;
    assert_eq!(listening["type"], "state");
    assert_eq!(listening["state"], "listening");
    let generation = listening["generation"].as_u64().unwrap() as u32;
    assert_eq!(listening["turn_id"], 1);

    let pcm = tone_pcm16(2_400);
    send_binary(&mut ws, input_frame(generation, 0, &pcm)).await;

    // The server's transcript/activity/observation events feed the policy;
    // only the final Granite transcript reaches the surface.
    let mut saw_thinking = false;
    let mut transcript = None;
    for _ in 0..12 {
        let message = recv_json(&mut ws).await;
        match message["type"].as_str() {
            Some("state") => {
                if message["state"] == "thinking" {
                    saw_thinking = true;
                }
            }
            Some("transcript") => {
                assert_eq!(message["text"], "final granite transcript", "{message}");
                assert_eq!(message["final"], true);
                assert_eq!(message["source"], "asr");
                transcript = Some(message);
                break;
            }
            Some("error") => panic!("unexpected error: {message}"),
            _ => {}
        }
    }
    assert!(saw_thinking, "policy commit should enter thinking");
    let transcript = transcript.expect("final transcript");
    assert_eq!(transcript["turn_id"], 1);
    assert_eq!(
        *stream_stats.open_model.lock().unwrap(),
        Some("fixture".to_owned())
    );
    assert!(stream_stats.audio_frames.load(Ordering::SeqCst) > 0);
    assert!(stream_stats.acks.load(Ordering::SeqCst) >= 3);
    let open = wait_for_event(&server.sink, "web.stream.open", Duration::from_secs(1)).await;
    assert_eq!(open["stream_id"], "s-fake");
    assert_eq!(open["sample_rate"], 16000);
    let commit = wait_for_event(&server.sink, "web.stream.commit", Duration::from_secs(1)).await;
    assert_eq!(commit["reason"], "turn_complete");
    assert_eq!(commit["turn_id"], 1);
    assert_eq!(commit["stream_id"], "s-fake");
    assert_eq!(commit["transcript_events"], 1);
    assert_eq!(commit["activity_events"], 1);
    assert_eq!(commit["observation_events"], 1);
    {
        let events = server.sink.events.lock().unwrap();
        assert!(!events.iter().any(|(kind, _, payload)| {
            kind == "web.transcript" && payload["text"] == "stream partial must not surface"
        }));
    }
    assert_eq!(
        asr.wavs.lock().unwrap().len(),
        1,
        "final Granite path ran once"
    );
    stream_task.abort();
    server.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ws_streaming_error_falls_back_to_tap_done_final_asr() {
    let (stream_addr, stream_stats, stream_task) =
        spawn_fake_stream_server(FakeStreamMode::ErrorThenIdle).await;
    let asr = Arc::new(FakeAsr::new("fallback granite transcript"));
    let chat = Arc::new(FakeChat::new(&["Fallback reply."]));
    let tts = Arc::new(FakeTts::new(&[&[9, 8, 7, 6]]));
    let stream_asr = StreamingAsrConfig {
        client: stream_ws_connect(stream_addr),
        policy: stream_policy(100),
    };
    let server = start_server_config_stream(
        web_config(8 * 1024 * 1024),
        asr.clone(),
        chat.clone(),
        tts.clone(),
        Some(stream_asr),
    )
    .await;

    let mut ws = ws_connect(server.addr).await;
    handshake(&mut ws).await;
    send_json(&mut ws, json!({"type": "ptt.down"})).await;
    let listening = recv_json(&mut ws).await;
    assert_eq!(listening["state"], "listening");
    let generation = listening["generation"].as_u64().unwrap() as u32;
    send_binary(&mut ws, input_frame(generation, 0, &tone_pcm16(2_400))).await;

    // A streaming error is logged but does not drop the buffered window.
    let stream_error =
        wait_for_event(&server.sink, "web.stream.error", Duration::from_secs(2)).await;
    assert!(stream_error["message"]
        .as_str()
        .unwrap()
        .contains("synthetic stream failure"));
    assert!(stream_stats.audio_frames.load(Ordering::SeqCst) > 0);

    // Tap Done (ptt.up) still commits via the full-context final ASR path.
    send_json(&mut ws, json!({"type": "ptt.up"})).await;
    let thinking = recv_json(&mut ws).await;
    assert_eq!(thinking["type"], "state");
    assert_eq!(thinking["state"], "thinking");
    let transcript = recv_json(&mut ws).await;
    assert_eq!(transcript["type"], "transcript");
    assert_eq!(transcript["text"], "fallback granite transcript");
    assert_eq!(transcript["final"], true);
    let commit = wait_for_event(&server.sink, "web.stream.commit", Duration::from_secs(1)).await;
    assert_eq!(commit["reason"], "tap_done");
    assert_eq!(asr.wavs.lock().unwrap().len(), 1);
    stream_task.abort();
    server.stop().await;
}
