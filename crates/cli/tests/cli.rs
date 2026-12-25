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
            "[hub]\nsocket_path = \"{}\"\nstate_dir = \"{}\"\n[audio]\nbackend = \"simulated\"\n",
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
    // audio.started + the test's system.started.
    assert_eq!(status.event_count, 2);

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
    assert!(
        text.contains("[ok   ] audio: simulated backend configured"),
        "{text}"
    );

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_cli_status_graph_play_record_and_errors() {
    use media_hub_protocol::audio::*;

    let running = start().await;
    let config = running.config_path.clone();
    let tmp = running._tmp.path().to_path_buf();

    // Status JSON.
    let config_clone = config.clone();
    let output =
        tokio::task::spawn_blocking(move || run_cli(&config_clone, &["--json", "audio", "status"]))
            .await
            .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let status: AudioStatusResult = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status.backend, "simulated");
    assert!(status.simulated);
    assert_eq!(status.buses.len(), 3);
    assert_eq!(status.duck_rules.len(), 2);
    assert_eq!(status.content_sink, "media_hub.content");

    // Human output for status and graph.
    let output = run_cli(&config, &["audio", "status"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("backend: simulated"), "{text}");
    assert!(text.contains("duck_rules:"), "{text}");
    let output = run_cli(&config, &["--json", "audio", "graph"]);
    assert!(output.status.success());
    let graph: GraphSnapshot = serde_json::from_slice(&output.stdout).unwrap();
    assert!(graph
        .streams
        .iter()
        .any(|s| s.name == "stream:content.sink"));
    let output = run_cli(&config, &["audio", "devices"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("local.default [default]"), "{text}");
    assert!(text.contains("sources:"), "{text}");

    // Mutations: gain with `-6dB` suffix, mute/unmute, duck list.
    let output = run_cli(&config, &["--json", "audio", "gain", "content", "-6dB"]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let gain: GainResult = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(gain.target, "bus:content");
    assert_eq!(gain.gain_db, -6.0);
    assert!(!gain.trace_id.as_str().is_empty());

    let output = run_cli(&config, &["--json", "audio", "mute", "bus:content"]);
    assert!(output.status.success());
    let muted: MuteResult = serde_json::from_slice(&output.stdout).unwrap();
    assert!(muted.muted);
    let output = run_cli(
        &config,
        &["--json", "audio", "mute", "bus:content", "--off"],
    );
    assert!(output.status.success());
    let muted: MuteResult = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!muted.muted);

    let output = run_cli(&config, &["--json", "audio", "duck", "list"]);
    assert!(output.status.success());
    let rules: DuckListResult = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rules.rules.len(), 2);

    // Play a small WAV via the CLI.
    let clip = tmp.join("tone.wav");
    let wav = media_hub_audio::wav::WavData {
        sample_rate: 48_000,
        channels: 1,
        samples: media_hub_audio::signal_gen::sine_tone(440.0, 48_000, 4_800, 1, 0.2),
    };
    media_hub_audio::wav::write_wav_pcm16(&clip, &wav).unwrap();
    let clip_arg = clip.display().to_string();
    let output = run_cli(
        &config,
        &[
            "--json",
            "audio",
            "play",
            &clip_arg,
            "--stream",
            "sfx.chime",
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let play: PlayResult = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(play.stream, "stream:sfx.chime");
    assert_eq!(play.frames, 4_800);
    assert_eq!(play.outcome, "finished");

    // Record 0.1 s from the simulated source.
    let rec = tmp.join("rec.wav");
    let rec_arg = rec.display().to_string();
    let output = run_cli(
        &config,
        &[
            "--json",
            "audio",
            "record",
            "--source",
            "local.default",
            "--seconds",
            "0.1",
            "--out",
            &rec_arg,
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let record: RecordResult = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(record.frames, 4_800);
    assert!((record.peak_db - -18.06).abs() < 0.1);
    assert!(rec.exists());

    // Monitor start/stop human output.
    let output = run_cli(&config, &["audio", "monitor", "start"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("monitor: active"), "{text}");
    let output = run_cli(&config, &["--json", "audio", "monitor", "stop"]);
    assert!(output.status.success());
    let stop: MonitorStopResult = serde_json::from_slice(&output.stdout).unwrap();
    assert!(!stop.monitor.active);
    assert_eq!(stop.monitor.frames, 4_800);

    // Typed error exit codes: not-found target -> 3, bad params -> 2.
    let output = run_cli(&config, &["audio", "link", "no.such.node", "bus:master"]);
    assert_eq!(output.status.code(), Some(3));
    let output = run_cli(&config, &["audio", "gain", "content", "loud"]);
    assert_eq!(output.status.code(), Some(2));
    let output = run_cli(
        &config,
        &[
            "--json", "audio", "duck", "add", "--by", "response", "--target", "content", "--db",
            "3",
        ],
    );
    assert_eq!(output.status.code(), Some(2));

    running.service.request_shutdown();
    let _ = tokio::time::timeout(Duration::from_secs(2), running.server).await;
}
