//! Conformance tests for the Loom HTTP clients and OpenCode adapter.

use media_hub_models::loom::{ChatMessage, ChatRequest, LoomClient, SpeechRequest};
use media_hub_models::opencode::{OpenCodeChat, OpenCodeConfig};
use media_hub_models::roles::{RoleBinding, RoleRegistry};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

#[derive(Debug)]
struct FakeRequest {
    method: String,
    path: String,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> FakeRequest {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0, "client closed before request headers");
        buffer.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buffer[..pos]).to_string();
            let mut lines = head.lines();
            let request_line = lines.next().unwrap();
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap().to_owned();
            let path = parts.next().unwrap().to_owned();
            let mut headers = BTreeMap::new();
            for line in lines {
                if let Some((name, value)) = line.split_once(':') {
                    headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
                }
            }
            let length = headers
                .get("content-length")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            let start = pos + 4;
            while buffer.len() < start + length {
                let n = stream.read(&mut chunk).unwrap();
                assert!(n > 0);
                buffer.extend_from_slice(&chunk[..n]);
            }
            return FakeRequest {
                method,
                path,
                body: buffer[start..start + length].to_vec(),
            };
        }
    }
}

type Handler = Box<dyn FnOnce(&FakeRequest, &mut TcpStream) + Send>;
type HandlerFactory = Box<dyn Fn(usize, &FakeRequest) -> Handler + Send>;

struct FakeServer {
    endpoint: String,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FakeServer {
    fn start(requests: usize, factory: HandlerFactory) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for index in 0..requests {
                let (mut stream, _) = listener.accept().unwrap();
                let request = read_request(&mut stream);
                let handler = factory(index, &request);
                handler(&request, &mut stream);
            }
        });
        Self {
            endpoint: format!("http://127.0.0.1:{port}"),
            handle: Some(handle),
        }
    }

    fn finish(mut self) {
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
    }
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &[u8]) {
    let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    stream.write_all(out.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    stream.flush().unwrap();
}

#[test]
fn health_and_chat_stream_over_loopback() {
    let server = FakeServer::start(
        3,
        Box::new(|index, request| match index {
            0 => {
                assert_eq!(request.method, "GET");
                assert_eq!(request.path, "/v1/status");
                Box::new(|_, stream| {
                    let body = br#"{"object":"list","data":[{"id":"chat-model","loom":{"kind":"chat","registration":"ready","parameters":{"primary":{"phase":"ready"}}}}]}"#;
                    respond(
                        stream,
                        "200 OK",
                        &[("Content-Type", "application/json")],
                        body,
                    );
                })
            }
            1 => {
                assert_eq!(request.method, "GET");
                assert_eq!(request.path, "/v1/models");
                Box::new(|_, stream| {
                    let body = br#"{"object":"list","data":[{"id":"chat-model","loom":{"kind":"chat","registration":"ready"}}]}"#;
                    respond(
                        stream,
                        "200 OK",
                        &[("Content-Type", "application/json")],
                        body,
                    );
                })
            }
            _ => {
                assert_eq!(request.path, "/v1/chat/completions");
                assert_eq!(request.method, "POST");
                Box::new(|_, stream| {
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
                    stream.write_all(head.as_bytes()).unwrap();
                    let events = [
                            "data: {\"model\":\"chat-model\",\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"world.\"}}]}\n\n",
                            ": keep-alive\n\n",
                            "data: [DONE]\n\n",
                        ];
                    for event in events {
                        let chunk = format!("{:x}\r\n{}\r\n", event.len(), event);
                        stream.write_all(chunk.as_bytes()).unwrap();
                        stream.flush().unwrap();
                    }
                    stream.write_all(b"0\r\n\r\n").unwrap();
                    stream.flush().unwrap();
                })
            }
        }),
    );
    let client = LoomClient::new(&server.endpoint).unwrap();
    let health = client.health();
    assert!(health.reachable);
    assert!(health.registration_ready, "{health:?}");
    assert_eq!(health.models[0].id, "chat-model");
    assert_eq!(health.models[0].kind.as_deref(), Some("chat"));

    let request = ChatRequest {
        model: "chat-model".to_owned(),
        messages: vec![ChatMessage {
            role: "user".to_owned(),
            content: "hi".to_owned(),
        }],
        temperature: Some(0.7),
        max_tokens: Some(64),
    };
    let mut deltas = Vec::new();
    let result = client
        .chat_stream(&request, &mut |delta| deltas.push(delta.to_owned()))
        .unwrap();
    assert_eq!(deltas, vec!["Hello ", "world."]);
    assert_eq!(result.text, "Hello world.");
    assert!(result.first_token_ms.is_some());
    assert_eq!(result.model.as_deref(), Some("chat-model"));
    server.finish();
}

#[test]
fn transcription_multipart_and_speech_stream() {
    let server = FakeServer::start(
        2,
        Box::new(|index, request| {
            if index == 0 {
                assert_eq!(request.path, "/v1/audio/transcriptions");
                let body = String::from_utf8_lossy(&request.body).to_string();
                assert!(body.contains("name=\"model\""), "{body}");
                assert!(body.contains("granite-model"), "{body}");
                assert!(body.contains("name=\"language\""), "{body}");
                assert!(
                    body.contains("name=\"file\"; filename=\"turn.wav\""),
                    "{body}"
                );
                assert!(body.contains("RIFF"), "wav bytes should be in multipart");
                Box::new(|_, stream| {
                    respond(
                        stream,
                        "200 OK",
                        &[("Content-Type", "application/json")],
                        br#"{"text":"hello from granite"}"#,
                    );
                })
            } else {
                assert_eq!(request.path, "/v1/audio/speech");
                assert_eq!(request.method, "POST");
                let payload: Value = serde_json::from_slice(&request.body).unwrap();
                assert_eq!(payload["voice"], "ryan");
                assert_eq!(payload["response_format"], "pcm");
                Box::new(|_, stream| {
                    stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: audio/pcm;rate=24000;channels=1\r\nTransfer-Encoding: chunked\r\n\r\n",
                        )
                        .unwrap();
                    // Deliberately split a PCM16 sample across HTTP chunks
                    // ("abc" + "defgh"): the client must carry the odd byte.
                    for part in [b"abc".as_slice(), b"defgh".as_slice()] {
                        let chunk = format!("{:x}\r\n", part.len());
                        stream.write_all(chunk.as_bytes()).unwrap();
                        stream.write_all(part).unwrap();
                        stream.write_all(b"\r\n").unwrap();
                        stream.flush().unwrap();
                    }
                    stream
                        .write_all(b"0\r\nLoom-Request-Metrics: first=1\r\n\r\n")
                        .unwrap();
                    stream.flush().unwrap();
                })
            }
        }),
    );
    let client = LoomClient::new(&server.endpoint).unwrap();
    let transcription = client
        .transcribe_wav(
            b"RIFF....",
            "turn.wav",
            "granite-model",
            Some("English"),
            None,
        )
        .unwrap();
    assert_eq!(transcription.text, "hello from granite");

    let request = SpeechRequest {
        model: "Qwen/Qwen3-TTS-12Hz-1.7B".to_owned(),
        input: "Nice try.".to_owned(),
        voice: Some("ryan".to_owned()),
        instructions: Some("Dry and sarcastic.".to_owned()),
        seed: Some(0),
        speed: None,
    };
    let mut pcm = Vec::new();
    let mut chunk_lengths = Vec::new();
    let result = client
        .speak_stream(&request, &mut |chunk| {
            chunk_lengths.push(chunk.len());
            pcm.extend_from_slice(chunk);
        })
        .unwrap();
    assert_eq!(pcm, b"abcdefgh");
    assert_eq!(result.bytes, 8);
    assert!(
        chunk_lengths.iter().all(|len| len % 2 == 0),
        "{chunk_lengths:?}"
    );
    assert_eq!(chunk_lengths.iter().sum::<usize>(), 8);
    server.finish();
}

#[test]
fn role_registry_resolves_endpoints() {
    let mut options = BTreeMap::new();
    options.insert("voice".to_owned(), Value::String("ryan".to_owned()));
    options.insert("seed".to_owned(), Value::from(0u64));
    let registry = RoleRegistry::from_parts(
        Some("http://127.0.0.1:18084".to_owned()),
        vec![
            RoleBinding {
                role: "tts".to_owned(),
                deployment: "Qwen/Qwen3-TTS-12Hz-1.7B".to_owned(),
                preset: Some("custom".to_owned()),
                endpoint: None,
                options: options.clone(),
            },
            RoleBinding {
                role: "asr".to_owned(),
                deployment: "ibm-granite/granite-speech-5.0-470m-turboctc".to_owned(),
                preset: None,
                endpoint: Some("http://127.0.0.1:18085".to_owned()),
                options: BTreeMap::new(),
            },
        ],
    );
    assert_eq!(
        registry.resolved_endpoint("tts"),
        Some("http://127.0.0.1:18084")
    );
    assert_eq!(
        registry.resolved_endpoint("asr"),
        Some("http://127.0.0.1:18085")
    );
    let tts = registry.binding("tts").unwrap();
    assert_eq!(tts.option_str("voice"), Some("ryan"));
    assert_eq!(tts.option_u64("seed"), Some(0));
    assert!(registry.client_for("tts").is_ok());
    assert!(registry.client_for("transcribe").is_err());
    assert!(registry.validate().is_empty());
}

#[test]
fn opencode_adapter_parses_json_events_and_keeps_session() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let args_file = tmp.path().join("args.txt");
    let script = tmp.path().join("fake-opencode");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\ncat <<'EOF'\n{{\"type\":\"step_start\",\"sessionID\":\"ses_test123\"}}\n{{\"type\":\"text\",\"sessionID\":\"ses_test123\",\"part\":{{\"text\":\"Dry reply.\"}}}}\n{{\"type\":\"step_finish\",\"sessionID\":\"ses_test123\",\"part\":{{\"cost\":0.0012,\"tokens\":{{\"input\":120,\"output\":4}}}}}}\nEOF\n",
            args_file.display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    let mut config = OpenCodeConfig::new(tmp.path().to_path_buf());
    config.binary = script.display().to_string();
    config.model = Some("openrouter/test-model".to_owned());
    let chat = OpenCodeChat::new(config);
    let first = chat.chat("hello").unwrap();
    assert_eq!(first.text, "Dry reply.");
    assert_eq!(first.session_id.as_deref(), Some("ses_test123"));
    assert!((first.cost_usd.unwrap() - 0.0012).abs() < 1e-9);
    assert_eq!(first.input_tokens, Some(120));
    assert_eq!(chat.session_id().as_deref(), Some("ses_test123"));
    let second = chat.chat("again").unwrap();
    assert_eq!(second.text, "Dry reply.");
    let logged = std::fs::read_to_string(&args_file).unwrap();
    assert!(logged.contains("--format\njson"), "{logged}");
    assert!(
        logged.contains("--model\nopenrouter/test-model"),
        "{logged}"
    );
    assert!(logged.contains("--session\nses_test123"), "{logged}");
}
