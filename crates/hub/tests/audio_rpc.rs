//! End-to-end RPC tests for the M1 audio plane over a real Unix socket with
//! the simulated backend (no PipeWire, GPU, or devices needed).

use media_hub_audio::wav::{write_wav_pcm16, WavData};
use media_hub_hub::paths::RuntimePaths;
use media_hub_hub::server::{bind_socket, serve_listener};
use media_hub_hub::{Config, Service};
use media_hub_protocol::audio::*;
use media_hub_protocol::*;
use media_hub_rpc::client::{ClientError, RpcClient};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::sync::Arc;

fn setup() -> (tempfile::TempDir, RuntimePaths, Arc<Service>) {
    let tmp = tempfile::tempdir().unwrap();
    let socket_path = tmp.path().join("hub.sock");
    let state_dir = tmp.path().join("state");
    let config_path = tmp.path().join("config.toml");
    let mut config = Config::default();
    config.audio.backend = "simulated".to_owned();
    config.hub.socket_path = Some(socket_path.clone());
    config.hub.state_dir = Some(state_dir.clone());
    let paths = RuntimePaths {
        config_path,
        config_explicit: false,
        config_exists: false,
        socket_path,
        state_dir,
    };
    let service = Service::new(paths.clone(), config, false).unwrap();
    service.record_event(KIND_SYSTEM_STARTED, None, None, json!({"test": true}));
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

fn write_tone(path: &std::path::Path, seconds: f64) {
    let data = WavData {
        sample_rate: 48_000,
        channels: 1,
        samples: media_hub_audio::signal_gen::sine_tone(
            440.0,
            48_000,
            (seconds * 48_000.0) as usize,
            1,
            0.2,
        ),
    };
    write_wav_pcm16(path, &data).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_graph_status_and_devices_roundtrip() {
    let (tmp, paths, service) = setup();
    let listener = bind_socket(&paths.socket_path).unwrap();
    let server = tokio::spawn(serve_listener(service.clone(), listener));
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();

    let status: AudioStatusResult = call(&mut client, methods::AUDIO_STATUS, None)
        .await
        .unwrap();
    assert_eq!(status.backend, "simulated");
    assert!(status.simulated);
    assert_eq!(status.format.sample_rate, 48_000);
    assert_eq!(status.format.quantum_frames, 480);
    assert_eq!(status.content_sink, "media_hub.content");
    assert!(!status.content_exported);
    assert_eq!(status.buses.len(), 3);
    assert_eq!(status.duck_rules.len(), 2);
    assert_eq!(status.duck_rules[0].target, "bus:content");
    assert_eq!(status.duck_rules[0].db, -12.0);
    assert!(status
        .streams
        .iter()
        .any(|s| s.name == "stream:content.sink" && s.class == StreamClass::Content));

    let devices: DevicesResult = call(&mut client, methods::AUDIO_DEVICES, None)
        .await
        .unwrap();
    assert_eq!(devices.backend, "simulated");
    assert!(devices
        .sources
        .iter()
        .any(|d| d.id == "local.default" && d.is_default));
    assert!(devices
        .sinks
        .iter()
        .any(|d| d.id == "local.default" && d.is_default));

    // `audio graph --json` is stable: repeated calls return identical JSON.
    let graph1 = client.call(methods::AUDIO_GRAPH, None).await.unwrap();
    let graph2 = client.call(methods::AUDIO_GRAPH, None).await.unwrap();
    assert_eq!(graph1, graph2);
    for key in [
        "backend",
        "simulated",
        "content_sink",
        "content_exported",
        "sources",
        "sinks",
        "buses",
        "streams",
        "links",
        "taps",
        "duck_rules",
    ] {
        assert!(graph1.get(key).is_some(), "missing key {key}");
    }
    let graph: GraphSnapshot = serde_json::from_value(graph1.clone()).unwrap();
    assert_eq!(graph.duck_rules.len(), 2);
    assert!(graph.links.contains(&LinkInfo {
        from: "bus:master".into(),
        to: "sink:local.default".into()
    }));

    let content: ContentStatusResult = call(&mut client, methods::AUDIO_CONTENT_STATUS, None)
        .await
        .unwrap();
    assert_eq!(content.sink_name, "media_hub.content");
    assert!(!content.exported);
    assert!(!content.active);

    service.request_shutdown();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
    let _ = tmp;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_mutations_carry_trace_ids_and_validate() {
    let (_tmp, paths, service) = setup();
    let listener = bind_socket(&paths.socket_path).unwrap();
    let server = tokio::spawn(serve_listener(service.clone(), listener));
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();

    let linked: LinkResult = call(
        &mut client,
        methods::AUDIO_LINK,
        Some(json!({"from": "stream:content.sink", "to": "bus:master"})),
    )
    .await
    .unwrap();
    assert!(linked.linked);
    assert_eq!(linked.from, "stream:content.sink");
    let trace: TraceResult = call(
        &mut client,
        methods::TRACE_GET,
        Some(json!({"trace_id": linked.trace_id})),
    )
    .await
    .unwrap();
    assert_eq!(trace.events.len(), 1);
    assert_eq!(trace.events[0].kind, KIND_AUDIO_LINK);

    // Duplicate link -> conflict; bad refs -> not_found/invalid_params.
    let err = client
        .call(
            methods::AUDIO_LINK,
            Some(json!({"from": "stream:content.sink", "to": "bus:master"})),
        )
        .await
        .unwrap_err();
    assert_eq!(
        match err {
            ClientError::Rpc(rpc) => rpc.error_code(),
            _ => None,
        },
        Some(ErrorCode::Conflict)
    );
    let err = client
        .call(
            methods::AUDIO_LINK,
            Some(json!({"from": "no.such.node", "to": "bus:master"})),
        )
        .await
        .unwrap_err();
    assert_eq!(
        match err {
            ClientError::Rpc(rpc) => rpc.error_code(),
            _ => None,
        },
        Some(ErrorCode::NotFound)
    );
    // Cycle rejected.
    let err = client
        .call(
            methods::AUDIO_LINK,
            Some(json!({"from": "bus:master", "to": "bus:content"})),
        )
        .await
        .unwrap_err();
    assert_eq!(
        match err {
            ClientError::Rpc(rpc) => rpc.error_code(),
            _ => None,
        },
        Some(ErrorCode::InvalidParams)
    );

    let unlinked: UnlinkResult = call(
        &mut client,
        methods::AUDIO_UNLINK,
        Some(json!({"from": "stream:content.sink", "to": "bus:master"})),
    )
    .await
    .unwrap();
    assert!(unlinked.unlinked);
    assert_ne!(unlinked.trace_id, linked.trace_id);

    // Gain / mute mutations.
    let gain: GainResult = call(
        &mut client,
        methods::AUDIO_GAIN,
        Some(json!({"target": "bus:content", "db": -6.0})),
    )
    .await
    .unwrap();
    assert_eq!(gain.target, "bus:content");
    assert_eq!(gain.gain_db, -6.0);
    let gain: GainResult = call(
        &mut client,
        methods::AUDIO_GAIN,
        Some(json!({"target": "content", "db": -3.0, "delta": true})),
    )
    .await
    .unwrap();
    assert_eq!(gain.gain_db, -9.0);
    let mute: MuteResult = call(
        &mut client,
        methods::AUDIO_MUTE,
        Some(json!({"target": "bus:content", "muted": true})),
    )
    .await
    .unwrap();
    assert!(mute.muted);

    // Duck rules list/add/remove + validation.
    let list: DuckListResult = call(&mut client, methods::AUDIO_DUCK_LIST, None)
        .await
        .unwrap();
    assert_eq!(list.rules.len(), 2);
    let added: DuckAddResult = call(
        &mut client,
        methods::AUDIO_DUCK_ADD,
        Some(json!({"when": "announcement", "target": "master", "db": -3.0})),
    )
    .await
    .unwrap();
    assert_eq!(added.rule.id, "duck-1");
    assert_eq!(added.rule.target, "bus:master");
    assert_eq!(added.rule.attack_ms, 150);
    assert_eq!(added.rule.release_ms, 400);
    let err = client
        .call(
            methods::AUDIO_DUCK_ADD,
            Some(json!({"when": "response", "target": "content", "db": 3.0})),
        )
        .await
        .unwrap_err();
    assert_eq!(
        match err {
            ClientError::Rpc(rpc) => rpc.error_code(),
            _ => None,
        },
        Some(ErrorCode::InvalidParams)
    );
    let removed: DuckRemoveResult = call(
        &mut client,
        methods::AUDIO_DUCK_REMOVE,
        Some(json!({"id": "duck-1"})),
    )
    .await
    .unwrap();
    assert_eq!(removed.removed, "duck-1");
    let err = client
        .call(methods::AUDIO_DUCK_REMOVE, Some(json!({"id": "duck-1"})))
        .await
        .unwrap_err();
    assert_eq!(
        match err {
            ClientError::Rpc(rpc) => rpc.error_code(),
            _ => None,
        },
        Some(ErrorCode::NotFound)
    );

    // Taps add/remove.
    let tap: TapAddResult = call(
        &mut client,
        methods::AUDIO_TAP_ADD,
        Some(json!({"target": "local.default", "name": "mic.tap", "ring_ms": 1000})),
    )
    .await
    .unwrap();
    assert_eq!(tap.tap.target, "source:local.default");
    assert_eq!(tap.tap.channels, 1);
    let removed: TapRemoveResult = call(
        &mut client,
        methods::AUDIO_TAP_REMOVE,
        Some(json!({"name": "mic.tap"})),
    )
    .await
    .unwrap();
    assert_eq!(removed.removed, "mic.tap");

    // Invalid params are rejected with a clear error.
    let err = client
        .call(
            methods::AUDIO_GAIN,
            Some(json!({"target": "content", "db": "loud"})),
        )
        .await
        .unwrap_err();
    assert_eq!(
        match err {
            ClientError::Rpc(rpc) => rpc.error_code(),
            _ => None,
        },
        Some(ErrorCode::InvalidParams)
    );

    // Every mutation recorded a trace event with its trace id.
    let recent: EventsRecentResult = call(
        &mut client,
        methods::EVENTS_RECENT,
        Some(json!({"limit": 50})),
    )
    .await
    .unwrap();
    for kind in [
        KIND_AUDIO_LINK,
        KIND_AUDIO_UNLINK,
        KIND_AUDIO_GAIN,
        KIND_AUDIO_MUTE,
        KIND_AUDIO_DUCK_ADD,
        KIND_AUDIO_DUCK_REMOVE,
        KIND_AUDIO_TAP_ADD,
        KIND_AUDIO_TAP_REMOVE,
    ] {
        let event = recent
            .events
            .iter()
            .find(|e| e.kind == kind)
            .unwrap_or_else(|| panic!("missing event kind {kind}"));
        assert!(event.trace_id.is_some(), "{kind} has no trace id");
    }

    service.request_shutdown();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_play_record_monitor_on_simulated_backend() {
    let (tmp, paths, service) = setup();
    let listener = bind_socket(&paths.socket_path).unwrap();
    let server = tokio::spawn(serve_listener(service.clone(), listener));
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();

    // Play a 0.2 s tone WAV; the simulated backend renders instantly.
    let clip_path = tmp.path().join("tone.wav");
    write_tone(&clip_path, 0.2);
    let play: PlayResult = call(
        &mut client,
        methods::AUDIO_PLAY,
        Some(json!({
            "file": clip_path.display().to_string(),
            "stream": "sfx.chime",
            "class": "sfx"
        })),
    )
    .await
    .unwrap();
    assert_eq!(play.stream, "stream:sfx.chime");
    assert_eq!(play.frames, 9_600);
    assert_eq!(play.duration_ms, 200);
    assert_eq!(play.outcome, "finished");
    assert!(play.waited);

    // Graph now shows the stream idle after playback; content status works.
    let graph: GraphSnapshot = call(&mut client, methods::AUDIO_GRAPH, None).await.unwrap();
    let stream = graph
        .streams
        .iter()
        .find(|s| s.name == "stream:sfx.chime")
        .unwrap();
    assert_eq!(stream.class, StreamClass::Sfx);
    assert_eq!(stream.state, "idle");
    assert!(graph
        .links
        .iter()
        .any(|l| l.from == "stream:sfx.chime" && l.to == "bus:interaction"));

    // Record 0.25 s of the deterministic simulated source (480 Hz tone).
    let rec_path = tmp.path().join("take.wav");
    let record: RecordResult = call(
        &mut client,
        methods::AUDIO_RECORD,
        Some(json!({
            "source": "local.default",
            "seconds": 0.25,
            "out": rec_path.display().to_string()
        })),
    )
    .await
    .unwrap();
    assert_eq!(record.frames, 12_000);
    assert_eq!(record.sample_rate, 48_000);
    assert_eq!(record.channels, 1);
    assert!((record.peak_db - -18.06).abs() < 0.1, "{}", record.peak_db);
    assert!((record.rms_db - -21.07).abs() < 0.15, "{}", record.rms_db);
    let decoded = media_hub_audio::wav::read_wav(&rec_path).unwrap();
    assert_eq!(decoded.frames(), 12_000);
    assert_eq!(decoded.sample_rate, 48_000);

    // Tap on the default source, feed it via a 0.25 s record, then dump it.
    let _tap: TapAddResult = call(
        &mut client,
        methods::AUDIO_TAP_ADD,
        Some(json!({"target": "local.default", "name": "mic.tap", "ring_ms": 500})),
    )
    .await
    .unwrap();
    let _rec2: RecordResult = call(
        &mut client,
        methods::AUDIO_RECORD,
        Some(json!({
            "source": "source:local.default",
            "seconds": 0.25,
            "out": tmp.path().join("take2.wav").display().to_string()
        })),
    )
    .await
    .unwrap();
    let tap_dump: RecordResult = call(
        &mut client,
        methods::AUDIO_RECORD,
        Some(json!({
            "source": "tap:mic.tap",
            "seconds": 0.25,
            "out": tmp.path().join("tap.wav").display().to_string()
        })),
    )
    .await
    .unwrap();
    assert_eq!(tap_dump.frames, 12_000);
    assert!((tap_dump.peak_db - -18.06).abs() < 0.1);

    // Monitor start/stop on the simulated backend yields a deterministic
    // 100 ms metering window (4800 frames, 10 quanta).
    let started: MonitorStartResult =
        call(&mut client, methods::AUDIO_MONITOR_START, Some(json!({})))
            .await
            .unwrap();
    assert!(started.monitor.active);
    assert_eq!(
        started.monitor.source.as_deref(),
        Some("source:local.default")
    );
    assert_eq!(started.monitor.frames, 4_800);
    assert_eq!(started.monitor.quanta, 10);
    let stopped: MonitorStopResult = call(&mut client, methods::AUDIO_MONITOR_STOP, None)
        .await
        .unwrap();
    assert!(!stopped.monitor.active);
    assert_eq!(stopped.monitor.frames, 4_800);
    assert!(stopped.monitor.active_quanta >= 1);
    assert!((stopped.monitor.peak_db - -18.06).abs() < 0.1);
    let err = client
        .call(methods::AUDIO_MONITOR_STOP, None)
        .await
        .unwrap_err();
    assert_eq!(
        match err {
            ClientError::Rpc(rpc) => rpc.error_code(),
            _ => None,
        },
        Some(ErrorCode::Conflict)
    );

    // Play a WAV that does not exist -> invalid params (from WAV loader).
    let err = client
        .call(
            methods::AUDIO_PLAY,
            Some(json!({"file": tmp.path().join("missing.wav").display().to_string()})),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::Rpc(_)));

    service.request_shutdown();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
}
