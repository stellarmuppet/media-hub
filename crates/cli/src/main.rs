//! `media-hub` CLI: daemon (`serve`) plus thin RPC clients and offline tools.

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
    let service = Service::new(paths.clone(), config, loaded.exists)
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
    println!(
        "media-hub {} listening on {} (pid {})",
        media_hub_hub::VERSION,
        paths.socket_path.display(),
        std::process::id()
    );
    let _ = std::io::stdout().flush();
    let result = serve_listener(service.clone(), listener).await;
    service.record_event(
        KIND_SYSTEM_STOPPING,
        None,
        None,
        json!({ "pid": std::process::id() }),
    );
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
