//! CLI process-level tests: spawn the real `media-hub` binary against a
//! temp socket/state dir.

use media_hub_hub::paths::RuntimePaths;
use media_hub_hub::server::{bind_socket, serve_listener};
use media_hub_hub::Service;
use media_hub_protocol::{methods, ShutdownResult, StatusResult};
use media_hub_rpc::client::RpcClient;
use serde_json::json;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

fn write_config(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("config.toml");
    let socket = dir.join("hub.sock");
    let state = dir.join("state");
    std::fs::write(
        &path,
        format!(
            "[hub]\nsocket_path = \"{}\"\nstate_dir = \"{}\"\n",
            socket.display(),
            state.display()
        ),
    )
    .unwrap();
    path
}

fn run_cli(config: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_media-hub"))
        .arg("--config")
        .arg(config)
        .args(args)
        .output()
        .expect("failed to spawn media-hub")
}

struct Running {
    _tmp: tempfile::TempDir,
    config_path: std::path::PathBuf,
    paths: RuntimePaths,
    service: Arc<Service>,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

async fn start() -> Running {
    let tmp = tempfile::tempdir().unwrap();
    let config_path = write_config(tmp.path());
    let loaded = media_hub_hub::load_config(&config_path, true).unwrap();
    let paths = RuntimePaths::resolve(Some(&config_path), &loaded.config);
    let service = Service::new(paths.clone(), loaded.config, true).unwrap();
    service.record_event(
        media_hub_protocol::KIND_SYSTEM_STARTED,
        None,
        None,
        json!({"test": true}),
    );
    let listener = bind_socket(&paths.socket_path).unwrap();
    let server = tokio::spawn(serve_listener(service.clone(), listener));
    Running {
        _tmp: tmp,
        config_path,
        paths,
        service,
        server,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_system_status_roundtrip_from_cli() {
    let running = start().await;
    let config = running.config_path.clone();
    let output =
        tokio::task::spawn_blocking(move || run_cli(&config, &["--json", "rpc", "system.status"]))
            .await
            .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: StatusResult = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status.name, "media-hub");
    assert_eq!(
        status.socket_path,
        running.paths.socket_path.display().to_string()
    );
    assert_eq!(status.event_count, 1);

    let output = run_cli(&running.config_path, &["system", "status"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("media-hub"), "{text}");
    assert!(text.contains("subsystems:"), "{text}");
    assert!(text.contains("stub"), "{text}");

    // Clean shutdown through the CLI itself.
    let output = run_cli(&running.config_path, &["system", "shutdown"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stopped = tokio::time::timeout(Duration::from_secs(2), running.server)
        .await
        .unwrap()
        .unwrap();
    assert!(stopped.is_ok());
    let _ = running.service;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_offline_reports_missing_socket_and_loom_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let config = write_config(tmp.path());
    let output = run_cli(&config, &["doctor"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("overall: problems found"), "{text}");
    assert!(text.contains("[error] socket:"), "{text}");
    assert!(text.contains("media-hub serve"), "{text}");
    assert!(text.contains("[warn ] loom:"), "{text}");
    assert!(text.contains("[warn ] audio:"), "{text}");

    let output = run_cli(&config, &["--json", "doctor"]);
    assert!(output.status.success());
    let report: media_hub_protocol::DoctorReport = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!report.ok);
    assert!(report.checks.iter().any(|c| c.name == "socket"));
    assert!(report.checks.iter().any(|c| c.name == "loom"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_against_running_daemon_is_ok() {
    let running = start().await;
    let config = running.config_path.clone();
    let output = tokio::task::spawn_blocking(move || run_cli(&config, &["--json", "doctor"]))
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: media_hub_protocol::DoctorReport = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report.ok, "{report:?}");
    let socket = report.checks.iter().find(|c| c.name == "socket").unwrap();
    assert_eq!(socket.status, media_hub_protocol::CheckStatus::Ok);
    let loom = report.checks.iter().find(|c| c.name == "loom").unwrap();
    assert_eq!(loom.status, media_hub_protocol::CheckStatus::Warn);
}

#[test]
fn schema_works_offline() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("missing.toml");
    let output = Command::new(env!("CARGO_BIN_EXE_media-hub"))
        .args(["--json", "schema"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let schemas: Vec<media_hub_protocol::MethodSchema> =
        serde_json::from_slice(&output.stdout).unwrap();
    assert!(schemas.iter().any(|m| m.name == methods::SYSTEM_STATUS));
    let _ = config;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_daemon_exits_with_backend_unavailable_code() {
    let tmp = tempfile::tempdir().unwrap();
    let config = write_config(tmp.path());
    let config_clone = config.clone();
    let output = tokio::task::spawn_blocking(move || run_cli(&config_clone, &["system", "status"]))
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("cannot reach media-hub daemon"), "{stderr}");
    assert!(stderr.contains("media-hub serve"), "{stderr}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reload_events_and_trace_from_cli() {
    let running = start().await;
    std::fs::write(
        &running.config_path,
        format!(
            "[hub]\nsocket_path = \"{}\"\nstate_dir = \"{}\"\n[activation]\npre_roll_ms = 321\n",
            running.paths.socket_path.display(),
            running.paths.state_dir.display()
        ),
    )
    .unwrap();
    let output = run_cli(&running.config_path, &["--json", "system", "reload"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reload: media_hub_protocol::ReloadResult = serde_json::from_slice(&output.stdout).unwrap();
    assert!(reload.reloaded);

    let output = run_cli(&running.config_path, &["--json", "trace", "last"]);
    assert!(output.status.success());
    let trace: media_hub_protocol::TraceResult = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(trace.trace_id, Some(reload.trace_id.clone()));
    assert_eq!(trace.events.len(), 1);

    let output = run_cli(&running.config_path, &["events", "recent", "--limit", "5"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("system.started"), "{text}");
    assert!(text.contains("system.reload"), "{text}");

    let mut client = RpcClient::connect(&running.paths.socket_path)
        .await
        .unwrap();
    let value = client.call(methods::SYSTEM_SHUTDOWN, None).await.unwrap();
    let shutdown: ShutdownResult = serde_json::from_value(value).unwrap();
    assert!(shutdown.shutting_down);
    let _ = tokio::time::timeout(Duration::from_secs(2), running.server).await;
}
