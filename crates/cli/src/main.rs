//! `media-hub` CLI: daemon (`serve`) plus thin RPC clients and offline tools.

mod models_cli;
mod talk;

use clap::{Parser, Subcommand};
use media_hub_hub::server::{bind_socket, serve_listener, BindError};
use media_hub_hub::{load_config, Config, RuntimePaths, Service};
use media_hub_protocol::*;
use media_hub_rpc::client::{Incoming, RpcClient};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

const EXIT_ERROR: u8 = 1;
const EXIT_USAGE: u8 = 2;
const EXIT_NOT_FOUND: u8 = 3;
const EXIT_CONFLICT: u8 = 4;
const EXIT_BACKEND_UNAVAILABLE: u8 = 5;

#[derive(Debug)]
struct CliError {
    exit: u8,
    text: String,
}

impl CliError {
    fn error(text: impl Into<String>) -> Self {
        Self {
            exit: EXIT_ERROR,
            text: text.into(),
        }
    }

    fn usage(text: impl Into<String>) -> Self {
        Self {
            exit: EXIT_USAGE,
            text: text.into(),
        }
    }

    fn from_rpc(err: RpcError) -> Self {
        let exit = match err.error_code() {
            Some(ErrorCode::NotFound) => EXIT_NOT_FOUND,
            Some(ErrorCode::Conflict) => EXIT_CONFLICT,
            Some(ErrorCode::BackendUnavailable) => EXIT_BACKEND_UNAVAILABLE,
            Some(ErrorCode::InvalidParams)
            | Some(ErrorCode::Usage)
            | Some(ErrorCode::MethodNotFound)
            | Some(ErrorCode::InvalidRequest)
            | Some(ErrorCode::ParseError) => EXIT_USAGE,
            _ => EXIT_ERROR,
        };
        let text = match err.hint() {
            Some(hint) => format!("{err}\n  hint: {hint}"),
            None => err.to_string(),
        };
        Self { exit, text }
    }
}

fn map_client_error(err: media_hub_rpc::client::ClientError) -> CliError {
    use media_hub_rpc::client::ClientError;
    match err {
        ClientError::Rpc(rpc) => CliError::from_rpc(rpc),
        ClientError::Io(io) => CliError {
            exit: EXIT_BACKEND_UNAVAILABLE,
            text: format!("lost connection to media-hub daemon: {io}"),
        },
        other => CliError::error(other.to_string()),
    }
}

#[derive(Debug, Parser)]
#[command(name = "media-hub", version, about = "media-hub daemon and RPC client")]
struct Cli {
    /// Emit machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Path to config.toml (default: $XDG_CONFIG_HOME/media-hub/config.toml).
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the daemon in the foreground.
    Serve,
    /// Send a raw JSON-RPC method call.
    Rpc {
        method: String,
        /// JSON params for the method (optional).
        params: Option<String>,
    },
    /// Print the RPC method schema (offline).
    Schema,
    /// Diagnose config, socket, state, and Loom readiness.
    Doctor,
    /// System methods (version, describe, status, doctor, metrics, reload, shutdown).
    System {
        #[command(subcommand)]
        command: SystemCommand,
    },
    /// Configuration methods.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Event log / notification methods.
    Events {
        #[command(subcommand)]
        command: EventsCommand,
    },
    /// Trace inspection methods.
    Trace {
        #[command(subcommand)]
        command: TraceCommand,
    },
    /// Audio plane methods (graph, mixing, ducking, taps, record/play, monitor).
    Audio {
        #[command(subcommand)]
        command: AudioCommand,
    },
    /// Model-plane debug CLIs (role status, Loom catalog, voices).
    Models {
        #[command(subcommand)]
        command: ModelsCommand,
    },
    /// ASR debug CLI (finite transcription against the configured role).
    Asr {
        #[command(subcommand)]
        command: AsrCommand,
    },
    /// TTS debug CLI (streaming synthesis against the configured role).
    Tts {
        #[command(subcommand)]
        command: TtsCommand,
    },
    /// Voice POC spike: push-to-talk TUI (Granite ASR + OpenCode/OpenRouter + Qwen3-TTS).
    Talk(talk::TalkArgs),
}

#[derive(Debug, Subcommand)]
enum ModelsCommand {
    /// Show configured model roles and Loom/OpenCode adapter health.
    Status,
    /// Print the `/v1/models` catalog from a Loom endpoint (default chat role).
    Catalog {
        #[arg(long)]
        role: Option<String>,
    },
    /// List or register voices on the TTS Loom endpoint.
    Voices {
        #[command(subcommand)]
        command: ModelsVoicesCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ModelsVoicesCommand {
    /// List voices reported by `/v1/audio/voices`.
    List {
        #[arg(long)]
        role: Option<String>,
    },
    /// Upload a WAV reference voice to `/v1/audio/voices`.
    Register {
        id: String,
        file: PathBuf,
        #[arg(long)]
        role: Option<String>,
        #[arg(long)]
        model: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum AsrCommand {
    /// Transcribe a WAV file with the configured ASR role (Granite by default).
    Listen {
        #[arg(long)]
        file: PathBuf,
        #[arg(long, default_value = "asr")]
        role: String,
        #[arg(long)]
        language: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum TtsCommand {
    /// Synthesize text to a 24 kHz WAV using the configured TTS role.
    Say {
        text: String,
        #[arg(long, default_value = "tts")]
        role: String,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        voice: Option<String>,
        #[arg(long)]
        instructions: Option<String>,
        #[arg(long)]
        seed: Option<u64>,
        /// Append to the daemon's `tts.response` stream and wait for playback.
        #[arg(long)]
        play: bool,
    },
}

#[derive(Debug, Subcommand)]
enum AudioCommand {
    /// Backend, timeline, devices, graph, monitor, and content summary.
    Status,
    /// List discovered audio sources/sinks and the content sink.
    Devices,
    /// Print the logical audio graph snapshot.
    Graph,
    /// Add a link (stream -> bus, bus -> bus, bus -> sink, source -> stream).
    Link { from: String, to: String },
    /// Remove a link.
    Unlink { from: String, to: String },
    /// Set or adjust stream/bus gain in dB (e.g. `audio gain content.music -6dB`).
    Gain {
        target: String,
        /// dB value, e.g. `-6`, `-6dB`, `3.5`.
        #[arg(allow_hyphen_values = true)]
        db: String,
        /// Add to the current gain instead of replacing it.
        #[arg(long)]
        delta: bool,
    },
    /// Mute a stream or bus (use --off to unmute).
    Mute {
        target: String,
        #[arg(long)]
        off: bool,
    },
    /// Inspect or edit duck rules.
    Duck {
        #[command(subcommand)]
        command: AudioDuckCommand,
    },
    /// Add or remove non-destructive taps.
    Tap {
        #[command(subcommand)]
        command: AudioTapCommand,
    },
    /// Record mono 48 kHz WAV from a source (or `tap:<name>` snapshot).
    Record {
        #[arg(long)]
        source: String,
        #[arg(long)]
        seconds: f64,
        #[arg(long)]
        out: PathBuf,
    },
    /// Play a WAV file on a stream (default `sfx.<file stem>`).
    Play {
        file: PathBuf,
        #[arg(long)]
        stream: Option<String>,
        /// Stream class: response, sfx, content, or announcement.
        #[arg(long)]
        class: Option<String>,
        /// Mark an announcement urgent so it preempts an active response.
        #[arg(long)]
        urgent: bool,
    },
    /// Start/stop live level metering.
    Monitor {
        #[command(subcommand)]
        command: AudioMonitorCommand,
    },
    /// Virtual content sink/bus status.
    Content {
        #[command(subcommand)]
        command: AudioContentCommand,
    },
}

#[derive(Debug, Subcommand)]
enum AudioDuckCommand {
    /// List duck rules with current applied attenuation.
    List,
    /// Add a duck rule.
    Add {
        /// Triggering stream class (`--by response|sfx|content|announcement`).
        #[arg(long = "by")]
        by: String,
        /// Target bus to duck (`content`, `bus:content`, `master`, ...).
        #[arg(long)]
        target: String,
        #[arg(long, allow_hyphen_values = true)]
        db: f64,
        #[arg(long, default_value_t = 150)]
        attack_ms: u32,
        #[arg(long, default_value_t = 400)]
        release_ms: u32,
        #[arg(long)]
        id: Option<String>,
    },
    /// Remove a duck rule by id.
    Remove { id: String },
}

#[derive(Debug, Subcommand)]
enum AudioTapCommand {
    /// Add a tap (ring defaults to 10 s).
    Add {
        target: String,
        #[arg(long)]
        name: String,
        /// Ring length, e.g. `10s`, `500ms`, or milliseconds.
        #[arg(long)]
        ring: Option<String>,
    },
    /// Remove a tap by name.
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
enum AudioMonitorCommand {
    /// Start metering a source (default: local.default).
    Start {
        #[arg(long)]
        source: Option<String>,
    },
    /// Stop metering and print the level summary.
    Stop,
}

#[derive(Debug, Subcommand)]
enum AudioContentCommand {
    /// Show content sink/bus status and current ducking.
    Status,
}

#[derive(Debug, Subcommand)]
enum SystemCommand {
    Version,
    Describe,
    Status,
    Doctor,
    Metrics,
    Reload,
    Shutdown,
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    Get,
}

#[derive(Debug, Subcommand)]
enum EventsCommand {
    Recent {
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    Subscribe {
        /// Only receive these event kinds (repeatable; default all).
        #[arg(long = "kind")]
        kinds: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum TraceCommand {
    Get { trace_id: String },
    Last,
    Follow { trace_id: Option<String> },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("media-hub: {}", err.text);
            ExitCode::from(err.exit)
        }
    }
}

fn print_json<T: Serialize>(value: &T) -> Result<(), CliError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| CliError::error(format!("failed to serialize output: {err}")))?;
    println!("{text}");
    Ok(())
}

fn config_path(config_flag: Option<&Path>) -> PathBuf {
    config_flag
        .map(Path::to_path_buf)
        .unwrap_or_else(media_hub_hub::paths::default_config_path)
}

/// Load config and resolve runtime paths for a client command.
fn resolve_client_paths(config_flag: Option<&Path>) -> Result<RuntimePaths, CliError> {
    let path = config_path(config_flag);
    let loaded = load_config(&path, config_flag.is_some()).map_err(|err| CliError {
        exit: EXIT_USAGE,
        text: err.to_string(),
    })?;
    Ok(RuntimePaths::resolve(config_flag, &loaded.config))
}

async fn connect(paths: &RuntimePaths) -> Result<RpcClient, CliError> {
    RpcClient::connect(&paths.socket_path)
        .await
        .map_err(|err| CliError {
            exit: EXIT_BACKEND_UNAVAILABLE,
            text: format!(
                "cannot reach media-hub daemon at {}: {err}\n  hint: start the daemon with `media-hub serve`",
                paths.socket_path.display()
            ),
        })
}

async fn call<T: DeserializeOwned>(
    client: &mut RpcClient,
    method: &str,
    params: Option<Value>,
) -> Result<T, CliError> {
    let value = client
        .call(method, params)
        .await
        .map_err(map_client_error)?;
    serde_json::from_value(value)
        .map_err(|err| CliError::error(format!("unexpected response from {method}: {err}")))
}

fn format_event(event: &Event) -> String {
    let trace = event
        .trace_id
        .as_ref()
        .map(|trace| trace.as_str())
        .unwrap_or("-");
    format!(
        "{:>9}ms  {:<24} trace={} {}",
        event.ts_mono_ms, event.kind, trace, event.payload
    )
}

fn print_doctor(report: &DoctorReport) {
    println!(
        "overall: {}",
        if report.ok { "ok" } else { "problems found" }
    );
    for check in &report.checks {
        let tag = match check.status {
            CheckStatus::Ok => "ok",
            CheckStatus::Warn => "warn",
            CheckStatus::Error => "error",
        };
        println!("[{tag:<5}] {}: {}", check.name, check.detail);
        if let Some(hint) = &check.hint {
            println!("        hint: {hint}");
        }
    }
}

fn print_status(status: &StatusResult) {
    println!("{} {} (pid {})", status.name, status.version, status.pid);
    println!("uptime_ms: {}", status.uptime_ms);
    println!("socket: {}", status.socket_path);
    println!("state_dir: {}", status.state_dir);
    println!(
        "config: {} (exists: {})",
        status.config_path, status.config_exists
    );
    println!(
        "log: {} (events: {}, ring: {})",
        status.log_path, status.event_count, status.ring_len
    );
    println!("subsystems:");
    for subsystem in &status.subsystems {
        println!(
            "  {:<8} [{}] {}",
            subsystem.name, subsystem.state, subsystem.detail
        );
    }
}

fn print_trace(result: &TraceResult) {
    match &result.trace_id {
        Some(trace_id) => println!("trace: {trace_id}"),
        None => println!("trace: (none)"),
    }
    for event in &result.events {
        println!("{}", format_event(event));
    }
}

async fn run(cli: Cli) -> Result<u8, CliError> {
    let json = cli.json;
    let config_flag = cli.config.as_deref();
    match cli.command {
        Command::Serve => run_serve(config_flag).await,
        Command::Schema => {
            let schemas = method_schemas();
            if json {
                print_json(&schemas)?;
            } else {
                println!("{:<24} {:<5} SUMMARY", "METHOD", "MUT");
                for schema in &schemas {
                    println!(
                        "{:<24} {:<5} {}",
                        schema.name,
                        if schema.mutating { "yes" } else { "no" },
                        schema.summary
                    );
                }
            }
            Ok(0)
        }
        Command::Doctor => run_doctor(config_flag, json).await,
        Command::Rpc { method, params } => {
            let params = match params {
                Some(text) => Some(
                    serde_json::from_str::<Value>(&text)
                        .map_err(|err| CliError::usage(format!("invalid params JSON: {err}")))?,
                ),
                None => None,
            };
            let paths = resolve_client_paths(config_flag)?;
            let mut client = connect(&paths).await?;
            let value = client
                .call(&method, params)
                .await
                .map_err(map_client_error)?;
            if json {
                print_json(&value)?;
            } else if let Some(text) = value.as_str() {
                println!("{text}");
            } else {
                print_json(&value)?;
            }
            Ok(0)
        }
        Command::System { command } => {
            let paths = resolve_client_paths(config_flag)?;
            let mut client = connect(&paths).await?;
            match command {
                SystemCommand::Version => {
                    let result: VersionResult =
                        call(&mut client, methods::SYSTEM_VERSION, None).await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        println!(
                            "{} {} (rpc {}, surface {}, event schema {})",
                            result.name,
                            result.version,
                            result.rpc_protocol,
                            result.surface_protocol,
                            result.event_schema_version
                        );
                    }
                }
                SystemCommand::Describe => {
                    let result: DescribeResult =
                        call(&mut client, methods::SYSTEM_DESCRIBE, None).await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        println!(
                            "{} {} ({})",
                            result.name, result.version, result.rpc_protocol
                        );
                        println!("{:<24} {:<5} SUMMARY", "METHOD", "MUT");
                        for schema in &result.methods {
                            println!(
                                "{:<24} {:<5} {}",
                                schema.name,
                                if schema.mutating { "yes" } else { "no" },
                                schema.summary
                            );
                        }
                        for note in &result.notes {
                            println!("note: {note}");
                        }
                    }
                }
                SystemCommand::Status => {
                    let result: StatusResult =
                        call(&mut client, methods::SYSTEM_STATUS, None).await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        print_status(&result);
                    }
                }
                SystemCommand::Doctor => {
                    let result: DoctorReport =
                        call(&mut client, methods::SYSTEM_DOCTOR, None).await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        print_doctor(&result);
                    }
                }
                SystemCommand::Metrics => {
                    let result: MetricsResult =
                        call(&mut client, methods::SYSTEM_METRICS, None).await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        print!("{}", result.text);
                    }
                }
                SystemCommand::Reload => {
                    let result: ReloadResult =
                        call(&mut client, methods::SYSTEM_RELOAD, None).await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        println!("reloaded {} (trace {})", result.path, result.trace_id);
                    }
                }
                SystemCommand::Shutdown => {
                    let result: ShutdownResult =
                        call(&mut client, methods::SYSTEM_SHUTDOWN, None).await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        println!(
                            "{} (trace {})",
                            if result.shutting_down {
                                "shutting down"
                            } else {
                                "shutdown requested"
                            },
                            result.trace_id
                        );
                    }
                }
            }
            Ok(0)
        }
        Command::Config { command } => {
            let paths = resolve_client_paths(config_flag)?;
            let mut client = connect(&paths).await?;
            match command {
                ConfigCommand::Get => {
                    let result: ConfigGetResult =
                        call(&mut client, methods::SYSTEM_CONFIG_GET, None).await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        println!("path: {}", result.path);
                        println!("exists: {}", result.exists);
                        print_json(&result.config)?;
                    }
                }
            }
            Ok(0)
        }
        Command::Events { command } => {
            let paths = resolve_client_paths(config_flag)?;
            let mut client = connect(&paths).await?;
            match command {
                EventsCommand::Recent { limit } => {
                    let result: EventsRecentResult = call(
                        &mut client,
                        methods::EVENTS_RECENT,
                        Some(json!({ "limit": limit })),
                    )
                    .await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        for event in &result.events {
                            println!("{}", format_event(event));
                        }
                    }
                }
                EventsCommand::Subscribe { kinds } => {
                    let params = if kinds.is_empty() {
                        None
                    } else {
                        Some(json!({ "kinds": kinds }))
                    };
                    let id = client
                        .send_request(methods::EVENTS_SUBSCRIBE, params)
                        .await
                        .map_err(map_client_error)?;
                    while let Some(message) =
                        client.read_message().await.map_err(map_client_error)?
                    {
                        match message {
                            Incoming::Notification(note) if note.method == "event" => {
                                if let Some(params) = note.params {
                                    if json {
                                        println!(
                                            "{}",
                                            serde_json::to_string(&params).unwrap_or_default()
                                        );
                                    } else {
                                        match serde_json::from_value::<Event>(params.clone()) {
                                            Ok(event) => println!("{}", format_event(&event)),
                                            Err(_) => println!("{params}"),
                                        }
                                    }
                                    let _ = std::io::stdout().flush();
                                }
                            }
                            Incoming::Notification(_) => {}
                            Incoming::Response(RpcResponse::Failure(failure))
                                if failure.id == id =>
                            {
                                return Err(CliError::from_rpc(failure.error));
                            }
                            Incoming::Response(RpcResponse::Success(success))
                                if success.id == id =>
                            {
                                if !json {
                                    eprintln!("subscribed to events (Ctrl-C to stop)");
                                }
                            }
                            Incoming::Response(_) => {}
                        }
                    }
                }
            }
            Ok(0)
        }
        Command::Trace { command } => {
            let paths = resolve_client_paths(config_flag)?;
            let mut client = connect(&paths).await?;
            match command {
                TraceCommand::Get { trace_id } => {
                    let result: TraceResult = call(
                        &mut client,
                        methods::TRACE_GET,
                        Some(json!({ "trace_id": trace_id })),
                    )
                    .await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        print_trace(&result);
                    }
                    Ok(0)
                }
                TraceCommand::Last => {
                    let result: TraceResult = call(&mut client, methods::TRACE_LAST, None).await?;
                    if json {
                        print_json(&result)?;
                    } else {
                        print_trace(&result);
                    }
                    Ok(0)
                }
                TraceCommand::Follow { trace_id } => {
                    let mut current: Option<TraceId> = trace_id.map(TraceId::new);
                    let mut printed = 0usize;
                    if !json {
                        eprintln!("following trace (Ctrl-C to stop)");
                    }
                    loop {
                        let result: TraceResult = match &current {
                            Some(trace_id) => {
                                call(
                                    &mut client,
                                    methods::TRACE_GET,
                                    Some(json!({ "trace_id": trace_id })),
                                )
                                .await?
                            }
                            None => {
                                let result: TraceResult =
                                    call(&mut client, methods::TRACE_LAST, None).await?;
                                if result.trace_id.is_some() {
                                    current = result.trace_id.clone();
                                }
                                result
                            }
                        };
                        for event in result.events.iter().skip(printed) {
                            if json {
                                println!("{}", serde_json::to_string(event).unwrap_or_default());
                            } else {
                                println!("{}", format_event(event));
                            }
                        }
                        printed = result.events.len();
                        let _ = std::io::stdout().flush();
                        tokio::select! {
                            _ = tokio::signal::ctrl_c() => break,
                            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                        }
                    }
                    Ok(0)
                }
            }
        }
        Command::Audio { command } => {
            let paths = resolve_client_paths(config_flag)?;
            let mut client = connect(&paths).await?;
            run_audio_command(&mut client, command, json).await
        }
        Command::Models { command } => {
            let (config, _paths) = load_config_and_paths(config_flag)?;
            let result = match command {
                ModelsCommand::Status => models_cli::print_models_status(&config, json),
                ModelsCommand::Catalog { role } => {
                    models_cli::run_models_catalog(&config, role.as_deref(), json)
                }
                ModelsCommand::Voices { command } => match command {
                    ModelsVoicesCommand::List { role } => {
                        models_cli::run_models_voices_list(&config, role.as_deref(), json)
                    }
                    ModelsVoicesCommand::Register {
                        id,
                        file,
                        role,
                        model,
                    } => models_cli::run_models_voices_register(
                        &config,
                        role.as_deref(),
                        &id,
                        &file.display().to_string(),
                        model.as_deref(),
                        json,
                    ),
                },
            };
            result.map(|_| 0).map_err(CliError::error)
        }
        Command::Asr { command } => {
            let (config, _paths) = load_config_and_paths(config_flag)?;
            match command {
                AsrCommand::Listen {
                    file,
                    role,
                    language,
                    prompt,
                } => models_cli::run_asr_listen(
                    &config,
                    &file,
                    &role,
                    language.as_deref(),
                    prompt.as_deref(),
                    json,
                )
                .map(|_| 0)
                .map_err(CliError::error),
            }
        }
        Command::Tts { command } => {
            let (config, paths) = load_config_and_paths(config_flag)?;
            match command {
                TtsCommand::Say {
                    text,
                    role,
                    out,
                    voice,
                    instructions,
                    seed,
                    play,
                } => models_cli::run_tts_say(
                    &config,
                    &paths,
                    &text,
                    &role,
                    out.as_deref(),
                    voice.as_deref(),
                    instructions.as_deref(),
                    seed,
                    play,
                    json,
                )
                .await
                .map(|_| 0)
                .map_err(CliError::error),
            }
        }
        Command::Talk(args) => {
            let (config, paths) = load_config_and_paths(config_flag)?;
            talk::talk_command(args, config, paths, json)
                .await
                .map(|_| 0)
                .map_err(CliError::error)
        }
    }
}

/// Load config and resolve runtime paths for offline/model commands.
fn load_config_and_paths(config_flag: Option<&Path>) -> Result<(Config, RuntimePaths), CliError> {
    let path = config_path(config_flag);
    let loaded = load_config(&path, config_flag.is_some()).map_err(|err| CliError {
        exit: EXIT_USAGE,
        text: err.to_string(),
    })?;
    let paths = RuntimePaths::resolve(config_flag, &loaded.config);
    Ok((loaded.config, paths))
}

fn parse_db(text: &str) -> Result<f32, CliError> {
    let trimmed = text.trim();
    let lower = trimmed.to_ascii_lowercase();
    let number = lower.strip_suffix("db").unwrap_or(&lower).trim().to_owned();
    number
        .parse::<f32>()
        .map_err(|_| CliError::usage(format!("invalid dB value '{text}' (try -6 or -6dB)")))
}

fn parse_ring_ms(text: &str) -> Result<u32, CliError> {
    let trimmed = text.trim().to_ascii_lowercase();
    let (number, multiplier) = if let Some(rest) = trimmed.strip_suffix("ms") {
        (rest, 1.0_f64)
    } else if let Some(rest) = trimmed.strip_suffix('s') {
        (rest, 1000.0_f64)
    } else {
        (trimmed.as_str(), 1.0_f64)
    };
    let value: f64 = number.trim().parse().map_err(|_| {
        CliError::usage(format!("invalid ring duration '{text}' (try 10s or 500ms)"))
    })?;
    let ms = (value * multiplier).round();
    if !ms.is_finite() || ms < 0.0 || ms > u32::MAX as f64 {
        return Err(CliError::usage(format!("invalid ring duration '{text}'")));
    }
    Ok(ms as u32)
}

fn print_monitor(monitor: &MonitorStatus) {
    println!(
        "monitor: {} source={} frames={} quanta={} active_quanta={} rms={:.2}dB peak={:.2}dB peak_hold={:.2}dB",
        if monitor.active { "active" } else { "stopped" },
        monitor.source.as_deref().unwrap_or("-"),
        monitor.frames,
        monitor.quanta,
        monitor.active_quanta,
        monitor.rms_db,
        monitor.peak_db,
        monitor.peak_hold_db,
    );
}

fn print_duck_rule(rule: &DuckRuleInfo) {
    println!(
        "rule {}: when={} target={} db={:.1} attack_ms={} release_ms={} active={} current_db={:.2}",
        rule.id,
        rule.when,
        rule.target,
        rule.db,
        rule.attack_ms,
        rule.release_ms,
        rule.active,
        rule.current_db
    );
}

fn print_audio_graph_parts(result: &GraphSnapshot) {
    println!(
        "backend: {} (simulated={}) content_sink: {} exported={}",
        result.backend, result.simulated, result.content_sink, result.content_exported
    );
    println!("buses:");
    for bus in &result.buses {
        println!(
            "  {} gain={:.1}dB muted={}",
            bus.name, bus.gain_db, bus.muted
        );
    }
    println!("streams:");
    if result.streams.is_empty() {
        println!("  (none)");
    }
    for stream in &result.streams {
        println!(
            "  {} class={} channels={} gain={:.1}dB muted={} state={}",
            stream.name, stream.class, stream.channels, stream.gain_db, stream.muted, stream.state
        );
    }
    println!("links:");
    for link in &result.links {
        println!("  {} -> {}", link.from, link.to);
    }
    println!("duck_rules:");
    if result.duck_rules.is_empty() {
        println!("  (none)");
    }
    for rule in &result.duck_rules {
        print_duck_rule(rule);
    }
    if !result.taps.is_empty() {
        println!("taps:");
        for tap in &result.taps {
            println!(
                "  {} -> {} ring_ms={} channels={} retained_frames={}",
                tap.name, tap.target, tap.ring_ms, tap.channels, tap.retained_frames
            );
        }
    }
}

async fn run_audio_command(
    client: &mut RpcClient,
    command: AudioCommand,
    json: bool,
) -> Result<u8, CliError> {
    match command {
        AudioCommand::Status => {
            let result: AudioStatusResult = call(client, methods::AUDIO_STATUS, None).await?;
            if json {
                print_json(&result)?;
            } else {
                println!(
                    "backend: {} (simulated={}) detail: {}",
                    result.backend, result.simulated, result.backend_detail
                );
                println!(
                    "format: {} Hz F32 stereo mix (analysis {} Hz, quantum {} frames)",
                    result.format.sample_rate,
                    result.format.analysis_sample_rate,
                    result.format.quantum_frames
                );
                println!(
                    "timeline: frame={} ts_mono_ms={} started_wall_ms={}",
                    result.timeline.frame,
                    result.timeline.ts_mono_ms,
                    result.timeline.started_wall_ms
                );
                println!(
                    "devices: sources={} sinks={} default_source={} default_sink={}",
                    result.sources.len(),
                    result.sinks.len(),
                    result.default_source,
                    result.default_sink
                );
                println!(
                    "content: sink={} exported={} active={} queued_frames={} frames_received={} duck_db={:.2}",
                    result.content.sink_name,
                    result.content.exported,
                    result.content.active,
                    result.content.queued_frames,
                    result.content.frames_received,
                    result.content.duck_db
                );
                print_monitor(&result.monitor);
                println!(
                    "counters: quanta={} frames={} clips={} captured_samples={} content_frames={}",
                    result.counters.quanta_rendered,
                    result.counters.frames_rendered,
                    result.counters.clips_played,
                    result.counters.samples_captured,
                    result.counters.content_frames_received
                );
                let snapshot = GraphSnapshot {
                    backend: result.backend,
                    simulated: result.simulated,
                    content_sink: result.content_sink,
                    content_exported: result.content_exported,
                    sources: result.sources,
                    sinks: result.sinks,
                    buses: result.buses,
                    streams: result.streams,
                    links: result.links,
                    taps: result.taps,
                    duck_rules: result.duck_rules,
                };
                print_audio_graph_parts(&snapshot);
            }
            Ok(0)
        }
        AudioCommand::Devices => {
            let result: DevicesResult = call(client, methods::AUDIO_DEVICES, None).await?;
            if json {
                print_json(&result)?;
            } else {
                println!(
                    "backend: {} (simulated={}) content_sink: {} exported={}",
                    result.backend, result.simulated, result.content_sink, result.content_exported
                );
                println!("sources:");
                for device in &result.sources {
                    println!(
                        "  {}{} — {}",
                        device.id,
                        if device.is_default { " [default]" } else { "" },
                        device.description
                    );
                }
                println!("sinks:");
                for device in &result.sinks {
                    println!(
                        "  {}{} — {}",
                        device.id,
                        if device.is_default { " [default]" } else { "" },
                        device.description
                    );
                }
            }
            Ok(0)
        }
        AudioCommand::Graph => {
            let result: GraphSnapshot = call(client, methods::AUDIO_GRAPH, None).await?;
            if json {
                print_json(&result)?;
            } else {
                print_audio_graph_parts(&result);
            }
            Ok(0)
        }
        AudioCommand::Link { from, to } => {
            let result: LinkResult = call(
                client,
                methods::AUDIO_LINK,
                Some(json!({"from": from, "to": to})),
            )
            .await?;
            if json {
                print_json(&result)?;
            } else {
                println!(
                    "linked {} -> {} (trace {})",
                    result.from, result.to, result.trace_id
                );
            }
            Ok(0)
        }
        AudioCommand::Unlink { from, to } => {
            let result: UnlinkResult = call(
                client,
                methods::AUDIO_UNLINK,
                Some(json!({"from": from, "to": to})),
            )
            .await?;
            if json {
                print_json(&result)?;
            } else {
                println!(
                    "unlinked {} -> {} (trace {})",
                    result.from, result.to, result.trace_id
                );
            }
            Ok(0)
        }
        AudioCommand::Gain { target, db, delta } => {
            let db = parse_db(&db)?;
            let result: GainResult = call(
                client,
                methods::AUDIO_GAIN,
                Some(json!({"target": target, "db": db, "delta": delta})),
            )
            .await?;
            if json {
                print_json(&result)?;
            } else {
                println!(
                    "gain {} = {:.1} dB (trace {})",
                    result.target, result.gain_db, result.trace_id
                );
            }
            Ok(0)
        }
        AudioCommand::Mute { target, off } => {
            let muted = !off;
            let result: MuteResult = call(
                client,
                methods::AUDIO_MUTE,
                Some(json!({"target": target, "muted": muted})),
            )
            .await?;
            if json {
                print_json(&result)?;
            } else {
                println!(
                    "{} {} (trace {})",
                    if result.muted { "muted" } else { "unmuted" },
                    result.target,
                    result.trace_id
                );
            }
            Ok(0)
        }
        AudioCommand::Duck { command } => match command {
            AudioDuckCommand::List => {
                let result: DuckListResult = call(client, methods::AUDIO_DUCK_LIST, None).await?;
                if json {
                    print_json(&result)?;
                } else if result.rules.is_empty() {
                    println!("(no duck rules)");
                } else {
                    for rule in &result.rules {
                        print_duck_rule(rule);
                    }
                }
                Ok(0)
            }
            AudioDuckCommand::Add {
                by,
                target,
                db,
                attack_ms,
                release_ms,
                id,
            } => {
                let result: DuckAddResult = call(
                    client,
                    methods::AUDIO_DUCK_ADD,
                    Some(json!({
                        "id": id,
                        "when": by,
                        "target": target,
                        "db": db,
                        "attack_ms": attack_ms,
                        "release_ms": release_ms,
                    })),
                )
                .await?;
                if json {
                    print_json(&result)?;
                } else {
                    println!("added rule (trace {})", result.trace_id);
                    print_duck_rule(&result.rule);
                }
                Ok(0)
            }
            AudioDuckCommand::Remove { id } => {
                let result: DuckRemoveResult =
                    call(client, methods::AUDIO_DUCK_REMOVE, Some(json!({"id": id}))).await?;
                if json {
                    print_json(&result)?;
                } else {
                    println!(
                        "removed duck rule {} (trace {})",
                        result.removed, result.trace_id
                    );
                }
                Ok(0)
            }
        },
        AudioCommand::Tap { command } => match command {
            AudioTapCommand::Add { target, name, ring } => {
                let ring_ms = match ring.as_deref() {
                    Some(text) => Some(parse_ring_ms(text)?),
                    None => None,
                };
                let result: TapAddResult = call(
                    client,
                    methods::AUDIO_TAP_ADD,
                    Some(json!({"target": target, "name": name, "ring_ms": ring_ms})),
                )
                .await?;
                if json {
                    print_json(&result)?;
                } else {
                    println!(
                        "tap {} -> {} ring_ms={} channels={} (trace {})",
                        result.tap.name,
                        result.tap.target,
                        result.tap.ring_ms,
                        result.tap.channels,
                        result.trace_id
                    );
                }
                Ok(0)
            }
            AudioTapCommand::Remove { name } => {
                let result: TapRemoveResult = call(
                    client,
                    methods::AUDIO_TAP_REMOVE,
                    Some(json!({"name": name})),
                )
                .await?;
                if json {
                    print_json(&result)?;
                } else {
                    println!("removed tap {} (trace {})", result.removed, result.trace_id);
                }
                Ok(0)
            }
        },
        AudioCommand::Record {
            source,
            seconds,
            out,
        } => {
            let out_text = out.display().to_string();
            let result: RecordResult = call(
                client,
                methods::AUDIO_RECORD,
                Some(json!({"source": source, "seconds": seconds, "out": out_text})),
            )
            .await?;
            if json {
                print_json(&result)?;
            } else {
                println!(
                    "recorded {} frames ({:.3} s, {} Hz mono) from {} -> {} (peak {:.2} dBFS, rms {:.2} dBFS, {} bytes, trace {})",
                    result.frames,
                    result.frames as f64 / result.sample_rate as f64,
                    result.sample_rate,
                    result.source,
                    result.out,
                    result.peak_db,
                    result.rms_db,
                    result.bytes,
                    result.trace_id
                );
            }
            Ok(0)
        }
        AudioCommand::Play {
            file,
            stream,
            class,
            urgent,
        } => {
            let file_text = file.display().to_string();
            let result: PlayResult = call(
                client,
                methods::AUDIO_PLAY,
                Some(json!({
                    "file": file_text,
                    "stream": stream,
                    "class": class,
                    "urgent": urgent,
                })),
            )
            .await?;
            if json {
                print_json(&result)?;
            } else {
                println!(
                    "{} {} from {} ({} frames, {} ms{}) (trace {})",
                    result.outcome,
                    result.stream,
                    result.file,
                    result.frames,
                    result.duration_ms,
                    if result.queued { ", was queued" } else { "" },
                    result.trace_id
                );
            }
            Ok(0)
        }
        AudioCommand::Monitor { command } => match command {
            AudioMonitorCommand::Start { source } => {
                let result: MonitorStartResult = call(
                    client,
                    methods::AUDIO_MONITOR_START,
                    Some(json!({"source": source})),
                )
                .await?;
                if json {
                    print_json(&result)?;
                } else {
                    print_monitor(&result.monitor);
                    println!("trace {}", result.trace_id);
                }
                Ok(0)
            }
            AudioMonitorCommand::Stop => {
                let result: MonitorStopResult =
                    call(client, methods::AUDIO_MONITOR_STOP, None).await?;
                if json {
                    print_json(&result)?;
                } else {
                    print_monitor(&result.monitor);
                    println!("trace {}", result.trace_id);
                }
                Ok(0)
            }
        },
        AudioCommand::Content { command } => match command {
            AudioContentCommand::Status => {
                let result: ContentStatusResult =
                    call(client, methods::AUDIO_CONTENT_STATUS, None).await?;
                if json {
                    print_json(&result)?;
                } else {
                    println!(
                        "content sink: {} exported={} active={} queued_frames={} frames_received={}",
                        result.sink_name,
                        result.exported,
                        result.active,
                        result.queued_frames,
                        result.frames_received
                    );
                    println!(
                        "bus {} gain={:.1}dB muted={} stream {} duck_db={:.2}",
                        result.bus, result.gain_db, result.muted, result.stream, result.duck_db
                    );
                    for rule in &result.duck_rules {
                        print_duck_rule(rule);
                    }
                }
                Ok(0)
            }
        },
    }
}

async fn run_serve(config_flag: Option<&Path>) -> Result<u8, CliError> {
    let path = config_path(config_flag);
    let loaded = load_config(&path, config_flag.is_some()).map_err(|err| CliError {
        exit: EXIT_USAGE,
        text: err.to_string(),
    })?;
    let config: Config = loaded.config;
    let paths = RuntimePaths::resolve(config_flag, &config);
    media_hub_hub::init_tracing(config.hub.log_filter.as_deref());

    // Bind the web listener first when enabled so an address conflict fails
    // before touching the control socket or opening the event store.
    let web_listener = if config.web.enabled {
        match media_hub_web::bind(&config.web.listen).await {
            Ok(listener) => Some(listener),
            Err(err) => {
                return Err(CliError {
                    exit: if err.kind() == std::io::ErrorKind::AddrInUse {
                        EXIT_CONFLICT
                    } else {
                        EXIT_ERROR
                    },
                    text: format!(
                        "failed to bind web listener on {}: {err}\n  hint: stop the other listener or change [web] listen in config.toml",
                        config.web.listen
                    ),
                })
            }
        }
    } else {
        None
    };

    let listener = bind_socket(&paths.socket_path).map_err(|err| match err {
        BindError::Conflict(path) => CliError {
            exit: EXIT_CONFLICT,
            text: format!(
                "another media-hub is already listening on {}\n  hint: stop it with `media-hub system shutdown` or configure a different hub.socket_path",
                path.display()
            ),
        },
        BindError::Io { .. } => CliError::error(err.to_string()),
    })?;
    let service = Service::new(paths.clone(), config.clone(), loaded.exists)
        .map_err(|err| CliError::error(format!("failed to open event store: {err}")))?;
    service.record_event(
        KIND_SYSTEM_STARTED,
        None,
        None,
        json!({
            "pid": std::process::id(),
            "version": media_hub_hub::VERSION,
            "socket": paths.socket_path.display().to_string(),
        }),
    );

    let web_task = if let Some(web_listener) = web_listener {
        let runtime = media_hub_hub::web::runtime_for(&service, &config, &paths, &config.web);
        service.record_event(
            "web.started",
            None,
            None,
            json!({
                "listen": config.web.listen,
                "surface_id": config.web.surface_id,
            }),
        );
        let shutdown = service.shutdown_receiver();
        let handle =
            tokio::spawn(
                async move { media_hub_web::serve(web_listener, runtime, shutdown).await },
            );
        println!(
            "web surface listening on http://{}/ (surface_id {})",
            config.web.listen, config.web.surface_id
        );
        println!(
            "  TLS/phone hint: tailscale serve --bg --https=443 http://{}",
            config.web.listen
        );
        Some(handle)
    } else {
        None
    };

    println!(
        "media-hub {} listening on {} (pid {})",
        media_hub_hub::VERSION,
        paths.socket_path.display(),
        std::process::id()
    );
    let _ = std::io::stdout().flush();
    let result = serve_listener(service.clone(), listener).await;
    if let Some(handle) = web_task {
        match tokio::time::timeout(Duration::from_secs(3), handle).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(err))) => eprintln!("media-hub: web listener ended with an error: {err}"),
            Ok(Err(err)) => eprintln!("media-hub: web listener task failed: {err}"),
            Err(_) => eprintln!("media-hub: web listener did not stop within 3 s"),
        }
        service.record_event("web.stopped", None, None, json!({}));
    }
    service.record_event(
        KIND_SYSTEM_STOPPING,
        None,
        None,
        json!({ "pid": std::process::id() }),
    );
    service.audio().shutdown();
    let _ = std::fs::remove_file(&paths.socket_path);
    result.map_err(|err| CliError::error(format!("server error: {err}")))?;
    Ok(0)
}

async fn run_doctor(config_flag: Option<&Path>, json: bool) -> Result<u8, CliError> {
    let path = config_path(config_flag);
    let (config, config_error) = match load_config(&path, config_flag.is_some()) {
        Ok(loaded) => (loaded.config, None),
        Err(err) => (Config::default(), Some(err)),
    };
    let paths = RuntimePaths::resolve(config_flag, &config);
    if config_error.is_none() {
        if let Ok(mut client) = RpcClient::connect(&paths.socket_path).await {
            if let Ok(value) = client.call(methods::SYSTEM_DOCTOR, None).await {
                if let Ok(report) = serde_json::from_value::<DoctorReport>(value) {
                    if json {
                        print_json(&report)?;
                    } else {
                        print_doctor(&report);
                    }
                    return Ok(0);
                }
            }
        }
    }
    let report = media_hub_hub::doctor::offline_report(&paths, &config, config_error.as_ref());
    if json {
        print_json(&report)?;
    } else {
        print_doctor(&report);
    }
    Ok(0)
}
