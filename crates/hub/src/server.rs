//! Unix-socket JSON-RPC server for `mh.rpc.v1`.

use crate::paths::RuntimePaths;
use crate::service::{now_wall_ms, Service};
use media_hub_protocol::*;
use media_hub_rpc::{read_line_limited, write_json_line, FrameError, MAX_MESSAGE_BYTES};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::broadcast;

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error("another media-hub is already listening on {}", .0.display())]
    Conflict(PathBuf),
    #[error("failed to prepare/bind socket {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Path the event log will use for today's daemon session.
pub fn started_log_path(paths: &RuntimePaths) -> PathBuf {
    paths
        .state_dir
        .join("sessions")
        .join(media_hub_store::utc_date(now_wall_ms()))
        .join("hub.jsonl")
}

/// Create the socket parent directory (0700) if needed.
pub fn prepare_socket_dir(socket_path: &Path) -> io::Result<()> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Bind the control socket (0600). Refuses to steal a live socket; removes a
/// stale socket file left behind by a crashed daemon.
pub fn bind_socket(socket_path: &Path) -> Result<UnixListener, BindError> {
    let io_err = |source| BindError::Io {
        path: socket_path.to_path_buf(),
        source,
    };
    prepare_socket_dir(socket_path).map_err(io_err)?;
    if socket_path.exists() {
        match std::os::unix::net::UnixStream::connect(socket_path) {
            Ok(_) => return Err(BindError::Conflict(socket_path.to_path_buf())),
            Err(_) => {
                std::fs::remove_file(socket_path).map_err(io_err)?;
            }
        }
    }
    let listener = UnixListener::bind(socket_path).map_err(io_err)?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
        .map_err(io_err)?;
    Ok(listener)
}

/// Accept connections until shutdown (`system.shutdown`, SIGINT, SIGTERM, or a
/// `true` on the service shutdown channel).
pub async fn serve_listener(service: Arc<Service>, listener: UnixListener) -> io::Result<()> {
    let mut shutdown = service.shutdown_receiver();
    let mut sigterm = signal(SignalKind::terminate())?;
    let signal_future = async {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    };
    tokio::pin!(signal_future);
    loop {
        tokio::select! {
            res = listener.accept() => {
                match res {
                    Ok((stream, _addr)) => {
                        let svc = Arc::clone(&service);
                        tokio::spawn(async move {
                            if let Err(err) = handle_connection(svc, stream).await {
                                tracing::debug!(%err, "rpc connection ended");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!(%err, "accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            _ = &mut signal_future => {
                tracing::info!("signal received; shutting down");
                break;
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
        }
    }
    service.request_shutdown();
    Ok(())
}

#[derive(Debug, Default)]
struct Action {
    /// `Some(kinds_filter)` subscribes (filter `None` = all kinds).
    subscribe: Option<Option<Vec<String>>>,
    unsubscribe: bool,
    shutdown: bool,
}

async fn write_failure(writer: &mut OwnedWriteHalf, id: RpcId, error: RpcError) -> io::Result<()> {
    write_json_line(
        writer,
        &RpcFailure {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            error,
        },
    )
    .await
}

async fn handle_connection(service: Arc<Service>, stream: UnixStream) -> io::Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut sub_rx: Option<broadcast::Receiver<Event>> = None;
    let mut sub_kinds: Option<HashSet<String>> = None;
    loop {
        let action: Action = if let Some(rx) = sub_rx.as_mut() {
            tokio::select! {
                biased;
                line = read_line_limited(&mut reader, MAX_MESSAGE_BYTES) => {
                    match line {
                        Ok(Some(bytes)) => handle_line(&service, &bytes, &mut write_half).await?,
                        Ok(None) => break,
                        Err(FrameError::TooLarge { max }) => {
                            let err = RpcError::new(
                                ErrorCode::InvalidRequest,
                                format!("message exceeds maximum size of {max} bytes"),
                            )
                            .with_hint("send one smaller JSON-RPC object per line");
                            write_failure(&mut write_half, RpcId::Null, err).await?;
                            break;
                        }
                        Err(FrameError::Io(err)) => return Err(err),
                    }
                }
                ev = rx.recv() => {
                    match ev {
                        Ok(event) => {
                            let wanted = sub_kinds
                                .as_ref()
                                .is_none_or(|kinds| kinds.contains(&event.kind));
                            if wanted {
                                let notification = RpcNotification {
                                    jsonrpc: JSONRPC_VERSION.to_owned(),
                                    method: "event".to_owned(),
                                    params: Some(serde_json::to_value(&event).unwrap_or(Value::Null)),
                                };
                                write_json_line(&mut write_half, &notification).await?;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "event subscriber lagged; events were dropped");
                        }
                        Err(broadcast::error::RecvError::Closed) => {}
                    }
                    Action::default()
                }
            }
        } else {
            match read_line_limited(&mut reader, MAX_MESSAGE_BYTES).await {
                Ok(Some(bytes)) => handle_line(&service, &bytes, &mut write_half).await?,
                Ok(None) => break,
                Err(FrameError::TooLarge { max }) => {
                    let err = RpcError::new(
                        ErrorCode::InvalidRequest,
                        format!("message exceeds maximum size of {max} bytes"),
                    )
                    .with_hint("send one smaller JSON-RPC object per line");
                    write_failure(&mut write_half, RpcId::Null, err).await?;
                    break;
                }
                Err(FrameError::Io(err)) => return Err(err),
            }
        };

        if action.unsubscribe {
            if sub_rx.take().is_some() {
                service.note_subscriber_removed();
            }
            sub_kinds = None;
        }
        if let Some(kinds) = action.subscribe {
            if sub_rx.is_none() {
                service.note_subscriber_added();
            }
            sub_rx = Some(service.subscribe_events());
            sub_kinds = kinds
                .filter(|list| !list.is_empty())
                .map(|list| list.into_iter().collect());
        }
        if action.shutdown {
            let _ = write_half.shutdown().await;
            break;
        }
    }
    if sub_rx.is_some() {
        service.note_subscriber_removed();
    }
    Ok(())
}

async fn handle_line(
    service: &Arc<Service>,
    bytes: &[u8],
    writer: &mut OwnedWriteHalf,
) -> io::Result<Action> {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.trim(),
        Err(_) => {
            write_failure(
                writer,
                RpcId::Null,
                RpcError::new(ErrorCode::ParseError, "message is not valid UTF-8"),
            )
            .await?;
            return Ok(Action::default());
        }
    };
    if text.is_empty() {
        return Ok(Action::default());
    }
    let value: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(err) => {
            write_failure(
                writer,
                RpcId::Null,
                RpcError::new(ErrorCode::ParseError, format!("invalid JSON: {err}"))
                    .with_hint("send one JSON-RPC 2.0 object per line"),
            )
            .await?;
            return Ok(Action::default());
        }
    };
    let fallback_id = value
        .get("id")
        .and_then(|id| serde_json::from_value::<RpcId>(id.clone()).ok())
        .unwrap_or(RpcId::Null);
    let request: RpcRequest = match serde_json::from_value(value) {
        Ok(request) => request,
        Err(err) => {
            write_failure(
                writer,
                fallback_id,
                RpcError::new(
                    ErrorCode::InvalidRequest,
                    format!("invalid JSON-RPC request: {err}"),
                ),
            )
            .await?;
            return Ok(Action::default());
        }
    };
    if request.jsonrpc != JSONRPC_VERSION {
        write_failure(
            writer,
            request.id,
            RpcError::new(ErrorCode::InvalidRequest, "jsonrpc must be \"2.0\""),
        )
        .await?;
        return Ok(Action::default());
    }
    service.note_request();
    let id = request.id.clone();
    match dispatch(service, &request.method, request.params) {
        Ok((result, action)) => {
            write_json_line(
                writer,
                &RpcSuccess {
                    jsonrpc: JSONRPC_VERSION.to_owned(),
                    id,
                    result,
                },
            )
            .await?;
            Ok(action)
        }
        Err(err) => {
            service.note_error();
            write_failure(writer, id, err).await?;
            Ok(Action::default())
        }
    }
}

fn parse_params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, RpcError> {
    let value = match params {
        None | Some(Value::Null) => json!({}),
        Some(value) => value,
    };
    serde_json::from_value(value).map_err(|err| {
        RpcError::new(ErrorCode::InvalidParams, format!("invalid params: {err}"))
            .with_hint("run `media-hub schema` for method summaries")
    })
}

fn to_value<T: serde::Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|err| {
        RpcError::new(
            ErrorCode::Internal,
            format!("failed to serialize response: {err}"),
        )
    })
}

fn dispatch(
    service: &Arc<Service>,
    method: &str,
    params: Option<Value>,
) -> Result<(Value, Action), RpcError> {
    if method.starts_with("audio.") {
        return match crate::audio_rpc::dispatch(service, method, params) {
            Some(result) => result.map(|value| (value, Action::default())),
            None => Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method '{method}'"),
            )
            .with_hint(
                "run `media-hub schema` or `media-hub rpc system.describe` to list methods",
            )),
        };
    }
    if method.starts_with("models.") {
        return match crate::models_rpc::dispatch(service, method, params) {
            Some(result) => result.map(|value| (value, Action::default())),
            None => Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method '{method}'"),
            )
            .with_hint(
                "run `media-hub schema` or `media-hub rpc system.describe` to list methods",
            )),
        };
    }
    let mut action = Action::default();
    let result = match method {
        methods::SYSTEM_VERSION => to_value(service.version_result())?,
        methods::SYSTEM_DESCRIBE => to_value(service.describe_result())?,
        methods::SYSTEM_STATUS => to_value(service.status_result())?,
        methods::SYSTEM_DOCTOR => to_value(service.doctor_report())?,
        methods::SYSTEM_METRICS => to_value(MetricsResult {
            text: service.metrics_text(),
        })?,
        methods::SYSTEM_CONFIG_GET => to_value(service.config_get_result())?,
        methods::SYSTEM_RELOAD => {
            let result = service.reload_config().map_err(|err| {
                RpcError::new(
                    ErrorCode::InvalidParams,
                    format!("config reload failed: {err}"),
                )
                .with_hint("fix the config file and retry; the previous config stays active")
            })?;
            to_value(result)?
        }
        methods::SYSTEM_SHUTDOWN => {
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_SYSTEM_SHUTDOWN,
                Some(trace_id.clone()),
                None,
                json!({"pid": std::process::id()}),
            );
            service.request_shutdown();
            action.shutdown = true;
            to_value(ShutdownResult {
                shutting_down: true,
                trace_id,
            })?
        }
        methods::EVENTS_SUBSCRIBE => {
            let parsed: EventsSubscribeParams = parse_params(params)?;
            let kinds = parsed.kinds.filter(|list| !list.is_empty());
            action.subscribe = Some(kinds.clone());
            to_value(SubscribeResult {
                subscribed: true,
                kinds,
            })?
        }
        methods::EVENTS_UNSUBSCRIBE => {
            action.unsubscribe = true;
            to_value(UnsubscribeResult { unsubscribed: true })?
        }
        methods::EVENTS_RECENT => {
            let parsed: EventsRecentParams = parse_params(params)?;
            let limit = parsed.limit.unwrap_or(50).clamp(1, 1000) as usize;
            to_value(EventsRecentResult {
                events: service.recent_events(limit),
            })?
        }
        methods::TRACE_GET => {
            let parsed: TraceGetParams = parse_params(params)?;
            let events = service.trace(&parsed.trace_id);
            to_value(TraceResult {
                trace_id: Some(parsed.trace_id),
                events,
                following: false,
            })?
        }
        methods::TRACE_LAST => {
            let (trace_id, events) = match service.last_trace() {
                Some((trace_id, events)) => (Some(trace_id), events),
                None => (None, Vec::new()),
            };
            to_value(TraceResult {
                trace_id,
                events,
                following: false,
            })?
        }
        methods::TRACE_FOLLOW => {
            let parsed: TraceFollowParams = parse_params(params)?;
            let (trace_id, events) = match parsed.trace_id {
                Some(trace_id) => {
                    let events = service.trace(&trace_id);
                    (Some(trace_id), events)
                }
                None => match service.last_trace() {
                    Some((trace_id, events)) => (Some(trace_id), events),
                    None => (None, Vec::new()),
                },
            };
            to_value(TraceResult {
                trace_id,
                events,
                following: true,
            })?
        }
        other => {
            return Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown method '{other}'"),
            )
            .with_hint(
                "run `media-hub schema` or `media-hub rpc system.describe` to list methods",
            ));
        }
    };
    Ok((result, action))
}
