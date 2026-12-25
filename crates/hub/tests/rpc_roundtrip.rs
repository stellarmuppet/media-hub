//! End-to-end RPC tests for the M0 foundations: real Unix socket, real
//! service, no GPU/weights/Loom/PipeWire.

use media_hub_hub::paths::RuntimePaths;
use media_hub_hub::server::{bind_socket, serve_listener};
use media_hub_hub::{Config, Service};
use media_hub_protocol::*;
use media_hub_rpc::client::{Incoming, RpcClient};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;

fn setup() -> (tempfile::TempDir, RuntimePaths, Config, Arc<Service>) {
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
    let service = Service::new(paths.clone(), config.clone(), false).unwrap();
    service.record_event(KIND_SYSTEM_STARTED, None, None, json!({"test": true}));
    (tmp, paths, config, service)
}

async fn start_server(
    service: &Arc<Service>,
    paths: &RuntimePaths,
) -> JoinHandle<std::io::Result<()>> {
    let listener = bind_socket(&paths.socket_path).unwrap();
    tokio::spawn(serve_listener(service.clone(), listener))
}

async fn call<T: DeserializeOwned>(
    client: &mut RpcClient,
    method: &str,
    params: Option<Value>,
) -> Result<T, RpcError> {
    let value = client.call(method, params).await.map_err(|err| match err {
        media_hub_rpc::client::ClientError::Rpc(rpc) => rpc,
        other => panic!("unexpected client error for {method}: {other}"),
    })?;
    Ok(serde_json::from_value(value).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_version_describe_config_metrics_roundtrip() {
    let (_tmp, paths, _config, service) = setup();
    let _server = start_server(&service, &paths).await;
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();

    let version: VersionResult = call(&mut client, methods::SYSTEM_VERSION, None)
        .await
        .unwrap();
    assert_eq!(version.name, "media-hub");
    assert_eq!(version.rpc_protocol, RPC_PROTOCOL);
    assert_eq!(version.surface_protocol, SURFACE_PROTOCOL);
    assert_eq!(version.event_schema_version, EVENT_SCHEMA_VERSION);

    let status: StatusResult = call(&mut client, methods::SYSTEM_STATUS, None)
        .await
        .unwrap();
    assert_eq!(status.name, "media-hub");
    assert_eq!(status.pid, std::process::id());
    assert_eq!(status.socket_path, paths.socket_path.display().to_string());
    assert_eq!(status.state_dir, paths.state_dir.display().to_string());
    // audio.started (emitted by Service::new) + the test's system.started.
    assert_eq!(status.event_count, 2);
    assert_eq!(status.ring_len, 2);
    assert!(!status.config_exists);
    assert!(status.log_path.ends_with("hub.jsonl"));
    let names: Vec<&str> = status.subsystems.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"audio") && names.contains(&"models"));
    let audio = status
        .subsystems
        .iter()
        .find(|s| s.name == "audio")
        .unwrap();
    assert_eq!(audio.state, "ready");
    assert!(audio.detail.contains("simulated"));
    assert!(status
        .subsystems
        .iter()
        .filter(|s| s.name != "audio")
        .all(|s| s.state == "stub"));

    let describe: DescribeResult = call(&mut client, methods::SYSTEM_DESCRIBE, None)
        .await
        .unwrap();
    assert_eq!(describe.rpc_protocol, RPC_PROTOCOL);
    let method_names: Vec<&str> = describe.methods.iter().map(|m| m.name.as_str()).collect();
    assert!(method_names.contains(&methods::SYSTEM_STATUS));
    assert!(method_names.contains(&methods::EVENTS_SUBSCRIBE));
    assert!(method_names.contains(&methods::TRACE_GET));
    assert!(method_names.contains(&methods::SYSTEM_RELOAD));
    assert!(describe
        .methods
        .iter()
        .any(|m| m.mutating && m.name == methods::SYSTEM_SHUTDOWN));
    assert!(!describe.notes.is_empty());

    let config: ConfigGetResult = call(&mut client, methods::SYSTEM_CONFIG_GET, None)
        .await
        .unwrap();
    assert_eq!(config.path, paths.config_path.display().to_string());
    assert!(!config.exists);
    assert_eq!(config.config["activation"]["wake_phrase"], "muppet");

    let metrics: MetricsResult = call(&mut client, methods::SYSTEM_METRICS, None)
        .await
        .unwrap();
    assert!(metrics.text.contains("media_hub_events_total 2"));
    assert!(metrics.text.contains("media_hub_audio_simulated 1"));
    assert!(metrics.text.contains("media_hub_audio_quanta_rendered 0"));
    assert!(metrics.text.contains("media_hub_events_ring_capacity"));
    assert!(metrics.text.contains("media_hub_rpc_requests_total"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_method_and_invalid_params_are_typed_errors() {
    let (_tmp, paths, _config, service) = setup();
    let _server = start_server(&service, &paths).await;
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();

    let err = client.call("no.such.method", None).await.unwrap_err();
    let RpcError { code, data, .. } = match err {
        media_hub_rpc::client::ClientError::Rpc(rpc) => rpc,
        other => panic!("unexpected: {other}"),
    };
    assert_eq!(code, ErrorCode::MethodNotFound.numeric());
    let data = data.unwrap();
    assert_eq!(data.code, "method_not_found");
    assert!(data.hint.unwrap().contains("schema"));

    let err = client
        .call(
            methods::EVENTS_RECENT,
            Some(json!({"limit": "not-a-number"})),
        )
        .await
        .unwrap_err();
    let rpc = match err {
        media_hub_rpc::client::ClientError::Rpc(rpc) => rpc,
        other => panic!("unexpected: {other}"),
    };
    assert_eq!(rpc.error_code(), Some(ErrorCode::InvalidParams));
    assert!(rpc.hint().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_reports_missing_loom_as_warning_and_bad_endpoint_as_error() {
    let (_tmp, paths, _config, service) = setup();
    let _server = start_server(&service, &paths).await;
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();

    let report: DoctorReport = call(&mut client, methods::SYSTEM_DOCTOR, None)
        .await
        .unwrap();
    assert!(
        report.ok,
        "default config should have no errors: {report:?}"
    );
    let loom = report.checks.iter().find(|c| c.name == "loom").unwrap();
    assert_eq!(loom.status, CheckStatus::Warn);
    assert!(loom.hint.is_some());
    let socket = report.checks.iter().find(|c| c.name == "socket").unwrap();
    assert_eq!(socket.status, CheckStatus::Ok);
    let audio = report.checks.iter().find(|c| c.name == "audio").unwrap();
    assert_eq!(audio.status, CheckStatus::Ok);
    assert!(audio.detail.contains("simulated"));

    // Point config at a dead Loom socket, reload, and check doctor reports it.
    std::fs::write(
        &paths.config_path,
        "[models]\nendpoint = \"unix:/tmp/media-hub-no-such-loom.sock\"\n",
    )
    .unwrap();
    let _reload: ReloadResult = call(&mut client, methods::SYSTEM_RELOAD, None)
        .await
        .unwrap();
    let report: DoctorReport = call(&mut client, methods::SYSTEM_DOCTOR, None)
        .await
        .unwrap();
    assert!(!report.ok);
    let loom = report.checks.iter().find(|c| c.name == "loom").unwrap();
    assert_eq!(loom.status, CheckStatus::Error);
    assert!(loom.detail.contains("cannot connect"), "{}", loom.detail);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_and_trace_roundtrip_including_failed_reload() {
    let (_tmp, paths, _config, service) = setup();
    let _server = start_server(&service, &paths).await;
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();

    // No traces yet.
    let last: TraceResult = call(&mut client, methods::TRACE_LAST, None).await.unwrap();
    assert!(last.trace_id.is_none());
    assert!(last.events.is_empty());

    std::fs::write(&paths.config_path, "[activation]\npre_roll_ms = 333\n").unwrap();
    let reload: ReloadResult = call(&mut client, methods::SYSTEM_RELOAD, None)
        .await
        .unwrap();
    assert!(reload.reloaded);
    assert_eq!(reload.path, paths.config_path.display().to_string());

    let trace: TraceResult = call(
        &mut client,
        methods::TRACE_GET,
        Some(json!({"trace_id": reload.trace_id})),
    )
    .await
    .unwrap();
    assert_eq!(trace.trace_id, Some(reload.trace_id.clone()));
    assert_eq!(trace.events.len(), 1);
    assert_eq!(trace.events[0].kind, KIND_SYSTEM_RELOAD);
    assert!(!trace.following);

    let last: TraceResult = call(&mut client, methods::TRACE_LAST, None).await.unwrap();
    assert_eq!(last.trace_id, Some(reload.trace_id.clone()));
    assert_eq!(last.events.len(), 1);

    // Failed reload: error is returned, previous config stays active, and the
    // failure is traced.
    std::fs::write(&paths.config_path, "[hub]\nbogus_key = true\n").unwrap();
    let err = client.call(methods::SYSTEM_RELOAD, None).await.unwrap_err();
    let rpc = match err {
        media_hub_rpc::client::ClientError::Rpc(rpc) => rpc,
        other => panic!("unexpected: {other}"),
    };
    assert_eq!(rpc.error_code(), Some(ErrorCode::InvalidParams));
    assert!(rpc.hint().unwrap().contains("previous config stays active"));

    let config: ConfigGetResult = call(&mut client, methods::SYSTEM_CONFIG_GET, None)
        .await
        .unwrap();
    assert_eq!(config.config["activation"]["pre_roll_ms"], 333);
    assert!(config.exists);

    let last: TraceResult = call(&mut client, methods::TRACE_LAST, None).await.unwrap();
    let last_id = last.trace_id.expect("failed reload should be traced");
    assert_ne!(last_id, reload.trace_id);
    assert_eq!(last.events.len(), 1);
    assert_eq!(last.events[0].kind, KIND_SYSTEM_RELOAD_FAILED);
    assert!(
        last.events[0].payload["error"]
            .as_str()
            .unwrap()
            .contains("unknown")
            || last.events[0].payload["error"]
                .as_str()
                .unwrap()
                .contains("bogus")
    );

    let recent: EventsRecentResult = call(
        &mut client,
        methods::EVENTS_RECENT,
        Some(json!({"limit": 10})),
    )
    .await
    .unwrap();
    let kinds: Vec<&str> = recent.events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec![
            KIND_AUDIO_STARTED,
            KIND_SYSTEM_STARTED,
            KIND_SYSTEM_RELOAD,
            KIND_SYSTEM_RELOAD_FAILED
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_subscribe_receives_notifications_and_filters_kinds() {
    let (_tmp, paths, _config, service) = setup();
    let _server = start_server(&service, &paths).await;
    let mut subscriber = RpcClient::connect(&paths.socket_path).await.unwrap();
    let mut actor = RpcClient::connect(&paths.socket_path).await.unwrap();

    let id = subscriber
        .send_request(
            methods::EVENTS_SUBSCRIBE,
            Some(json!({"kinds": [KIND_SYSTEM_RELOAD]})),
        )
        .await
        .unwrap();
    match subscriber.read_message().await.unwrap().unwrap() {
        Incoming::Response(RpcResponse::Success(success)) => {
            assert_eq!(success.id, id);
            let result: SubscribeResult = serde_json::from_value(success.result).unwrap();
            assert!(result.subscribed);
            assert_eq!(result.kinds, Some(vec![KIND_SYSTEM_RELOAD.to_owned()]));
        }
        other => panic!("unexpected: {other:?}"),
    }

    std::fs::write(&paths.config_path, "[activation]\npre_roll_ms = 401\n").unwrap();
    let reload: ReloadResult = call(&mut actor, methods::SYSTEM_RELOAD, None)
        .await
        .unwrap();

    let note = tokio::time::timeout(Duration::from_secs(2), subscriber.next_notification())
        .await
        .expect("timed out waiting for event notification")
        .unwrap()
        .unwrap();
    assert_eq!(note.method, "event");
    let event: Event = serde_json::from_value(note.params.unwrap()).unwrap();
    assert_eq!(event.kind, KIND_SYSTEM_RELOAD);
    assert_eq!(event.trace_id, Some(reload.trace_id));

    // Shutdown event is filtered out by the kinds filter: no notification.
    let _shutdown: ShutdownResult = call(&mut actor, methods::SYSTEM_SHUTDOWN, None)
        .await
        .unwrap();
    let filtered =
        tokio::time::timeout(Duration::from_millis(200), subscriber.next_notification()).await;
    assert!(
        filtered.is_err(),
        "filtered event should not be delivered: {filtered:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_event_and_server_stop() {
    let (_tmp, paths, _config, service) = setup();
    let server = start_server(&service, &paths).await;
    let mut client = RpcClient::connect(&paths.socket_path).await.unwrap();
    let shutdown: ShutdownResult = call(&mut client, methods::SYSTEM_SHUTDOWN, None)
        .await
        .unwrap();
    assert!(shutdown.shutting_down);

    let stopped = tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("server did not stop")
        .unwrap();
    assert!(stopped.is_ok());

    // Trace for shutdown contains the event.
    let trace = service.trace(&shutdown.trace_id);
    assert_eq!(trace.len(), 1);
    assert_eq!(trace[0].kind, KIND_SYSTEM_SHUTDOWN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_message_is_rejected_with_error_response() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (_tmp, paths, _config, service) = setup();
    let _server = start_server(&service, &paths).await;
    let stream = tokio::net::UnixStream::connect(&paths.socket_path)
        .await
        .unwrap();
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = tokio::io::BufReader::new(read_half);
    let mut huge = vec![b'a'; media_hub_rpc::MAX_MESSAGE_BYTES + 16];
    huge.push(b'\n');
    // The server may close before the whole write is consumed; ignore write errors.
    let _ = write_half.write_all(&huge).await;
    let mut line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
        .await
        .expect("timed out")
        .unwrap();
    assert!(n > 0, "expected an error response");
    let response: RpcResponse = serde_json::from_str(line.trim()).unwrap();
    match response {
        RpcResponse::Failure(failure) => {
            assert_eq!(failure.error.error_code(), Some(ErrorCode::InvalidRequest));
            assert!(failure.error.message.contains("maximum size"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}
