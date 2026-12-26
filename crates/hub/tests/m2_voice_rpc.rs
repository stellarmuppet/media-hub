//! End-to-end RPC tests for M2 model-plane RPCs and the PTT/append/cancel
//! audio-plane additions used by the voice POC (simulated audio, fake Loom).

use media_hub_audio::signal_gen::sine_tone;
use media_hub_audio::wav::{write_wav_pcm16, WavData};
use media_hub_hub::paths::RuntimePaths;
use media_hub_hub::server::{bind_socket, serve_listener};
use media_hub_hub::{Config, Service};
use media_hub_protocol::audio::*;
use media_hub_protocol::*;
use media_hub_rpc::client::{ClientError, RpcClient};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;

fn setup(roles: bool) -> (tempfile::TempDir, RuntimePaths, Arc<Service>) {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("hub.sock");
    let state_dir = tmp.path().join("state");
    let mut config = Config::default();
    config.audio.backend = "simulated".to_owned();
    config.hub.socket_path = Some(socket_path.clone());
    config.hub.state_dir = Some(state_dir.clone());
    if roles {
        let mut options = std::collections::BTreeMap::new();
        options.insert("adapter".into(), toml::Value::String("opencode".into()));
        options.insert("binary".into(), toml::Value::String("sh".into()));
        options.insert(
            "model".into(),
            toml::Value::String("openrouter/test-model".into()),
        );
        options.insert("workspace".into(), toml::Value::String("/tmp".into()));
        config.models.roles.insert(
            "chat".into(),
            media_hub_hub::config::ModelRoleConfig {
                deployment: "companion".into(),
                preset: None,
                endpoint: None,
                options,
            },
        );
    }
    let paths = RuntimePaths {
        config_path: tmp.path().join("config.toml"),
        config_explicit: false,
        config_exists: false,
        socket_path,
        state_dir,
    };
    let service = Service::new(paths.clone(), config, false).unwrap();
    (tmp, paths, service)
}

async fn call<T: DeserializeOwned>(
    client: &mut RpcClient,
    method: &str,
    params: Option<Value>,
) -> Result<T, RpcError> {
    let value = client.call(method, params).await.map_err(|err| match err {
        ClientError::Rpc(rpc) => rpc,
        other => panic!("unexpected client error for {method}: {other}"),
    })?;
    Ok(serde_json::from_value(value).unwrap())
}

fn write_tone24(path: &std::path::Path, seconds: f64) {
    let data = WavData {
        sample_rate: 24_000,
        channels: 1,
        samples: sine_tone(440.0, 24_000, (seconds * 24_000.0) as usize, 1, 0.2),
    };
    write_wav_pcm16(path, &data).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ptt_append_cancel_roundtrip_simulated() {
    let (tmp, paths, service) = setup(false);
    let listener = bind_socket(&paths.socket_path).unwrap();
    let server = tokio::spawn(serve_listener(service.clone(), listener));
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();

    // PTT start/stop returns a mono 48 kHz WAV (simulated captures 1 s).
    let started: PttStartResult = call(&mut client, methods::AUDIO_PTT_START, None)
        .await
        .unwrap();
    let out = tmp.path().join("ptt.wav");
    let stopped: PttStopResult = call(
        &mut client,
        methods::AUDIO_PTT_STOP,
        Some(json!({"id": started.id, "out": out.display().to_string()})),
    )
    .await
    .unwrap();
    assert_eq!(stopped.frames, 48_000);
    assert_eq!(stopped.sample_rate, 48_000);
    assert!(out.exists());
    assert!(stopped.bytes > 44);

    // Cancel of a second capture removes it; stopping it afterwards is NotFound.
    let second: PttStartResult = call(&mut client, methods::AUDIO_PTT_START, None)
        .await
        .unwrap();
    let cancelled: PttCancelResult = call(
        &mut client,
        methods::AUDIO_PTT_CANCEL,
        Some(json!({"id": second.id})),
    )
    .await
    .unwrap();
    assert!(cancelled.cancelled);
    let err = call::<PttStopResult>(
        &mut client,
        methods::AUDIO_PTT_STOP,
        Some(json!({"id": second.id, "out": out.display().to_string()})),
    )
    .await
    .unwrap_err();
    assert_eq!(err.error_code(), Some(ErrorCode::NotFound));

    // Append streaming chunks to tts.response: first starts the clip, second
    // appends to it; cancel counts the active clip.
    let chunk = tmp.path().join("chunk.wav");
    write_tone24(&chunk, 0.25);
    let first: AppendResult = call(
        &mut client,
        methods::AUDIO_APPEND,
        Some(json!({"file": chunk.display().to_string(), "stream": "tts.response", "class": "response"})),
    )
    .await
    .unwrap();
    assert_eq!(first.stream, "stream:tts.response");
    assert!(!first.appended);
    // 24 kHz mono 0.25 s (6000 frames) resampled to the 48 kHz mix (12000).
    assert_eq!(first.frames, 12_000);
    let second: AppendResult = call(
        &mut client,
        methods::AUDIO_APPEND,
        Some(json!({"file": chunk.display().to_string(), "stream": "tts.response"})),
    )
    .await
    .unwrap();
    assert!(second.appended);
    let cancelled: CancelResult = call(
        &mut client,
        methods::AUDIO_CANCEL,
        Some(json!({"stream": "tts.response"})),
    )
    .await
    .unwrap();
    assert!(cancelled.cancelled >= 1);

    // Streaming raw PCM16 (24 kHz mono) append keeps resampler state across
    // chunks; the second chunk appends to the active clip.
    let raw_all: Vec<i16> = sine_tone(440.0, 24_000, 4_800, 1, 0.2)
        .iter()
        .map(|v| (v * 32767.0) as i16)
        .collect();
    let all_bytes: Vec<u8> = raw_all.iter().flat_map(|v| v.to_le_bytes()).collect();
    let (part1, part2) = all_bytes.split_at(4_000);
    let pcm1 = tmp.path().join("part1.pcm");
    let pcm2 = tmp.path().join("part2.pcm");
    std::fs::write(&pcm1, part1).unwrap();
    std::fs::write(&pcm2, part2).unwrap();
    let first_pcm: AppendResult = call(
        &mut client,
        methods::AUDIO_APPEND_PCM,
        Some(json!({"file": pcm1.display().to_string(), "stream": "tts.response", "class": "response", "sample_rate": 24000, "channels": 1})),
    )
    .await
    .unwrap();
    assert!(!first_pcm.appended);
    assert!(first_pcm.frames > 1_900, "{}", first_pcm.frames);
    let second_pcm: AppendResult = call(
        &mut client,
        methods::AUDIO_APPEND_PCM,
        Some(json!({"file": pcm2.display().to_string(), "stream": "tts.response", "class": "response", "sample_rate": 24000, "channels": 1})),
    )
    .await
    .unwrap();
    assert!(second_pcm.appended);
    assert!(
        first_pcm.frames + second_pcm.frames > 9_400,
        "{}",
        first_pcm.frames + second_pcm.frames
    );
    let cancelled: CancelResult = call(
        &mut client,
        methods::AUDIO_CANCEL,
        Some(json!({"stream": "tts.response"})),
    )
    .await
    .unwrap();
    assert!(cancelled.cancelled >= 1);

    // Clean shutdown.
    let _ = client.call(methods::SYSTEM_SHUTDOWN, None).await.unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn models_roles_and_health_rpc() {
    let (tmp, paths, service) = setup(true);
    let listener = bind_socket(&paths.socket_path).unwrap();
    let server = tokio::spawn(serve_listener(service.clone(), listener));
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();

    let roles: ModelRolesResult = call(&mut client, methods::MODELS_ROLES, None)
        .await
        .unwrap();
    assert_eq!(roles.roles.len(), 1);
    assert_eq!(roles.roles[0].role, "chat");
    assert_eq!(roles.roles[0].deployment, "companion");
    assert_eq!(
        roles.roles[0]
            .options
            .get("adapter")
            .and_then(Value::as_str),
        Some("opencode")
    );

    let health: ModelsHealthResult = call(&mut client, methods::MODELS_HEALTH, None)
        .await
        .unwrap();
    assert_eq!(health.roles.len(), 1);
    assert!(health.roles[0].reachable, "{:?}", health.roles[0]);
    assert_eq!(health.roles[0].role, "chat");
    assert!(health.roles[0].endpoint.is_none());

    let _ = client.call(methods::SYSTEM_SHUTDOWN, None).await.unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
    drop(tmp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn models_catalog_rpc_against_fake_loom() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let fake = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap();
        let text = String::from_utf8_lossy(&buf[..n]);
        assert!(text.starts_with("GET /v1/models HTTP/1.1"), "{text}");
        let body = br#"{"object":"list","data":[{"id":"chat-model","loom":{"kind":"chat","registration":"ready"}}]}"#;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
    });
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("hub.sock");
    let mut config = Config::default();
    config.audio.backend = "simulated".to_owned();
    config.models.endpoint = Some(format!("http://127.0.0.1:{port}"));
    config.models.roles.insert(
        "chat".into(),
        media_hub_hub::config::ModelRoleConfig {
            deployment: "chat-model".into(),
            ..Default::default()
        },
    );
    let paths = RuntimePaths {
        config_path: tmp.path().join("config.toml"),
        config_explicit: false,
        config_exists: false,
        socket_path,
        state_dir: tmp.path().join("state"),
    };
    let service = Service::new(paths.clone(), config, false).unwrap();
    let listener = bind_socket(&paths.socket_path).unwrap();
    let server = tokio::spawn(serve_listener(service.clone(), listener));
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();
    let params: ModelsCatalogParams = serde_json::from_value(json!({"role": "chat"})).unwrap();
    let result: ModelsCatalogResult = call(
        &mut client,
        methods::MODELS_CATALOG,
        Some(serde_json::to_value(params).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(result.endpoint, format!("http://127.0.0.1:{port}"));
    assert_eq!(result.catalog["data"][0]["id"].as_str(), Some("chat-model"));
    let _ = client.call(methods::SYSTEM_SHUTDOWN, None).await.unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
    fake.join().unwrap();
}
