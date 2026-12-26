//! RPC dispatch for the `audio.*` namespace (M1 audio plane).

use crate::service::Service;
use media_hub_audio::AudioError;
use media_hub_protocol::audio::*;
use media_hub_protocol::*;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;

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

fn to_value<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|err| {
        RpcError::new(
            ErrorCode::Internal,
            format!("failed to serialize audio response: {err}"),
        )
    })
}

fn map_audio_err(err: AudioError) -> RpcError {
    let message = err.to_string();
    let (code, hint) = match err {
        AudioError::NotFound(_) => (
            ErrorCode::NotFound,
            "run `media-hub audio status` / `audio graph` / `audio devices` to list valid names",
        ),
        AudioError::InvalidParams(_) => (
            ErrorCode::InvalidParams,
            "run `media-hub schema` for audio.* method parameters",
        ),
        AudioError::Conflict(_) => (
            ErrorCode::Conflict,
            "inspect current state with `media-hub audio status`",
        ),
        AudioError::BackendUnavailable(_) => (
            ErrorCode::BackendUnavailable,
            "check the audio backend (`media-hub doctor`)",
        ),
        AudioError::Io(_) => (
            ErrorCode::Internal,
            "check the path and permissions reported in the error",
        ),
    };
    RpcError::new(code, message).with_hint(hint)
}

fn ok<T: Serialize>(result: Result<T, AudioError>) -> Result<Value, RpcError> {
    to_value(result.map_err(map_audio_err)?)
}

/// Dispatch an `audio.*` method; returns `None` for other namespaces.
pub(crate) fn dispatch(
    service: &Arc<Service>,
    method: &str,
    params: Option<Value>,
) -> Option<Result<Value, RpcError>> {
    Some(dispatch_inner(service, method, params))
}

fn dispatch_inner(
    service: &Arc<Service>,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let audio = service.audio();
    match method {
        methods::AUDIO_STATUS => ok(audio.with_engine(|e| Ok(e.status_result()))),
        methods::AUDIO_DEVICES => ok(audio.with_engine(|e| Ok(e.devices_result()))),
        methods::AUDIO_GRAPH => ok(audio.with_engine(|e| Ok(e.graph_snapshot()))),
        methods::AUDIO_CONTENT_STATUS => ok(audio.with_engine(|e| Ok(e.content_status()))),
        methods::AUDIO_LINK => {
            let parsed: LinkParams = parse_params(params)?;
            let linked = audio
                .with_engine(|e| e.link(&parsed.from, &parsed.to))
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_LINK,
                Some(trace_id.clone()),
                None,
                json!({"from": linked.from, "to": linked.to}),
            );
            to_value(LinkResult {
                trace_id,
                from: linked.from,
                to: linked.to,
                linked: true,
            })
        }
        methods::AUDIO_UNLINK => {
            let parsed: LinkParams = parse_params(params)?;
            let unlinked = audio
                .with_engine(|e| e.unlink(&parsed.from, &parsed.to))
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_UNLINK,
                Some(trace_id.clone()),
                None,
                json!({"from": unlinked.from, "to": unlinked.to}),
            );
            to_value(UnlinkResult {
                trace_id,
                from: unlinked.from,
                to: unlinked.to,
                unlinked: true,
            })
        }
        methods::AUDIO_GAIN => {
            let parsed: GainParams = parse_params(params)?;
            let result = audio
                .with_engine(|e| e.gain(&parsed.target, parsed.db, parsed.delta))
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_GAIN,
                Some(trace_id.clone()),
                None,
                json!({"target": result.target, "gain_db": result.gain_db, "delta": parsed.delta}),
            );
            to_value(GainResult {
                trace_id,
                target: result.target,
                gain_db: result.gain_db,
            })
        }
        methods::AUDIO_MUTE => {
            let parsed: MuteParams = parse_params(params)?;
            let muted = parsed.muted.unwrap_or(true);
            let result = audio
                .with_engine(|e| e.mute(&parsed.target, muted))
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_MUTE,
                Some(trace_id.clone()),
                None,
                json!({"target": result.target, "muted": result.muted}),
            );
            to_value(MuteResult {
                trace_id,
                target: result.target,
                muted: result.muted,
            })
        }
        methods::AUDIO_DUCK_LIST => ok(audio.with_engine(|e| Ok(e.duck_list()))),
        methods::AUDIO_DUCK_ADD => {
            let parsed: DuckAddParams = parse_params(params)?;
            let rule = audio
                .with_engine(|e| e.duck_add(&parsed))
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_DUCK_ADD,
                Some(trace_id.clone()),
                None,
                json!({
                    "id": rule.id,
                    "when": rule.when,
                    "target": rule.target,
                    "db": rule.db,
                    "attack_ms": rule.attack_ms,
                    "release_ms": rule.release_ms,
                }),
            );
            to_value(DuckAddResult { trace_id, rule })
        }
        methods::AUDIO_DUCK_REMOVE => {
            let parsed: DuckRemoveParams = parse_params(params)?;
            let removed = audio
                .with_engine(|e| e.duck_remove(&parsed))
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_DUCK_REMOVE,
                Some(trace_id.clone()),
                None,
                json!({"id": removed}),
            );
            to_value(DuckRemoveResult { trace_id, removed })
        }
        methods::AUDIO_TAP_ADD => {
            let parsed: TapAddParams = parse_params(params)?;
            let tap = audio
                .with_engine(|e| e.tap_add(&parsed.target, &parsed.name, parsed.ring_ms))
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_TAP_ADD,
                Some(trace_id.clone()),
                None,
                json!({"name": tap.name, "target": tap.target, "ring_ms": tap.ring_ms}),
            );
            to_value(TapAddResult { trace_id, tap })
        }
        methods::AUDIO_TAP_REMOVE => {
            let parsed: TapRemoveParams = parse_params(params)?;
            let removed = audio
                .with_engine(|e| e.tap_remove(&parsed.name))
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_TAP_REMOVE,
                Some(trace_id.clone()),
                None,
                json!({"name": removed}),
            );
            to_value(TapRemoveResult { trace_id, removed })
        }
        methods::AUDIO_PLAY => {
            let parsed: PlayParams = parse_params(params)?;
            let class = match parsed.class.as_deref() {
                Some(text) => Some(StreamClass::parse(text).ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::InvalidParams,
                        format!(
                            "unknown stream class '{text}' (use response, sfx, content, or announcement)"
                        ),
                    )
                    .with_hint("omit class to infer it from the stream name")
                })?),
                None => None,
            };
            let outcome = audio
                .play(
                    &parsed.file,
                    parsed.stream.as_deref(),
                    class,
                    parsed.urgent.unwrap_or(false),
                )
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_PLAY,
                Some(trace_id.clone()),
                None,
                json!({
                    "stream": outcome.stream,
                    "file": outcome.file,
                    "frames": outcome.frames,
                    "duration_ms": outcome.duration_ms,
                    "queued": outcome.queued,
                    "waited": outcome.waited,
                    "outcome": outcome.outcome,
                }),
            );
            to_value(PlayResult {
                trace_id,
                stream: outcome.stream,
                file: outcome.file,
                frames: outcome.frames,
                duration_ms: outcome.duration_ms,
                queued: outcome.queued,
                waited: outcome.waited,
                outcome: outcome.outcome,
            })
        }
        methods::AUDIO_RECORD => {
            let parsed: RecordParams = parse_params(params)?;
            let outcome = audio
                .record(&parsed.source, parsed.seconds, &parsed.out)
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_RECORD,
                Some(trace_id.clone()),
                None,
                json!({
                    "source": outcome.source,
                    "out": outcome.out,
                    "frames": outcome.frames,
                    "seconds": outcome.seconds,
                    "peak_db": outcome.peak_db,
                    "rms_db": outcome.rms_db,
                }),
            );
            to_value(RecordResult {
                trace_id,
                source: outcome.source,
                out: outcome.out,
                seconds: outcome.seconds,
                frames: outcome.frames,
                sample_rate: outcome.sample_rate,
                channels: outcome.channels,
                peak_db: outcome.peak_db,
                rms_db: outcome.rms_db,
                bytes: outcome.bytes,
            })
        }
        methods::AUDIO_MONITOR_START => {
            let parsed: MonitorStartParams = parse_params(params)?;
            let monitor = audio
                .monitor_start(parsed.source.as_deref())
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_MONITOR_START,
                Some(trace_id.clone()),
                None,
                json!({"source": monitor.source}),
            );
            to_value(MonitorStartResult { trace_id, monitor })
        }
        methods::AUDIO_MONITOR_STOP => {
            let monitor = audio.monitor_stop().map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_MONITOR_STOP,
                Some(trace_id.clone()),
                None,
                json!({
                    "frames": monitor.frames,
                    "quanta": monitor.quanta,
                    "rms_db": monitor.rms_db,
                    "peak_db": monitor.peak_db,
                }),
            );
            to_value(MonitorStopResult { trace_id, monitor })
        }
        methods::AUDIO_PTT_START => {
            let _parsed: PttStartParams = parse_params(params)?;
            let id = audio.ptt_start().map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_PTT_START,
                Some(trace_id.clone()),
                None,
                json!({"id": id}),
            );
            to_value(PttStartResult { id })
        }
        methods::AUDIO_PTT_STOP => {
            let parsed: PttStopParams = parse_params(params)?;
            let outcome = audio
                .ptt_stop(parsed.id, &parsed.out)
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_PTT_STOP,
                Some(trace_id.clone()),
                None,
                json!({
                    "id": parsed.id,
                    "out": outcome.out,
                    "frames": outcome.frames,
                    "seconds": outcome.seconds,
                    "peak_db": outcome.peak_db,
                    "rms_db": outcome.rms_db,
                }),
            );
            to_value(PttStopResult {
                trace_id,
                id: parsed.id,
                out: outcome.out,
                frames: outcome.frames,
                seconds: outcome.seconds,
                sample_rate: outcome.sample_rate,
                channels: outcome.channels,
                peak_db: outcome.peak_db,
                rms_db: outcome.rms_db,
                bytes: outcome.bytes,
            })
        }
        methods::AUDIO_PTT_CANCEL => {
            let parsed: PttCancelParams = parse_params(params)?;
            let cancelled = audio.ptt_cancel(parsed.id);
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_PTT_CANCEL,
                Some(trace_id.clone()),
                None,
                json!({"id": parsed.id, "cancelled": cancelled}),
            );
            to_value(PttCancelResult {
                trace_id,
                id: parsed.id,
                cancelled,
            })
        }
        methods::AUDIO_APPEND => {
            let parsed: AppendParams = parse_params(params)?;
            let class = match parsed.class.as_deref() {
                Some(text) => Some(StreamClass::parse(text).ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::InvalidParams,
                        format!(
                            "unknown stream class '{text}' (use response, sfx, content, or announcement)"
                        ),
                    )
                    .with_hint("omit class to infer it from the stream name")
                })?),
                None => None,
            };
            let outcome = audio
                .append(&parsed.file, parsed.stream.as_deref(), class)
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_APPEND,
                Some(trace_id.clone()),
                None,
                json!({
                    "stream": outcome.stream,
                    "file": outcome.file,
                    "frames": outcome.frames,
                    "duration_ms": outcome.duration_ms,
                    "appended": outcome.appended,
                }),
            );
            to_value(AppendResult {
                trace_id,
                stream: outcome.stream,
                file: outcome.file,
                frames: outcome.frames,
                duration_ms: outcome.duration_ms,
                appended: outcome.appended,
            })
        }
        methods::AUDIO_APPEND_PCM => {
            let parsed: AppendPcmParams = parse_params(params)?;
            let class = match parsed.class.as_deref() {
                Some(text) => Some(StreamClass::parse(text).ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::InvalidParams,
                        format!(
                            "unknown stream class '{text}' (use response, sfx, content, or announcement)"
                        ),
                    )
                    .with_hint("omit class to infer it from the stream name")
                })?),
                None => None,
            };
            let outcome = audio
                .append_pcm(
                    &parsed.file,
                    parsed.stream.as_deref(),
                    class,
                    parsed.sample_rate.unwrap_or(24_000),
                    parsed.channels.unwrap_or(1),
                )
                .map_err(map_audio_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_APPEND_PCM,
                Some(trace_id.clone()),
                None,
                json!({
                    "stream": outcome.stream,
                    "file": outcome.file,
                    "frames": outcome.frames,
                    "duration_ms": outcome.duration_ms,
                    "appended": outcome.appended,
                }),
            );
            to_value(AppendResult {
                trace_id,
                stream: outcome.stream,
                file: outcome.file,
                frames: outcome.frames,
                duration_ms: outcome.duration_ms,
                appended: outcome.appended,
            })
        }
        methods::AUDIO_CANCEL => {
            let parsed: CancelParams = parse_params(params)?;
            let cancelled = audio.cancel(parsed.stream.as_deref());
            let trace_id = service.mint_trace_id();
            service.record_event(
                KIND_AUDIO_CANCEL,
                Some(trace_id.clone()),
                None,
                json!({"stream": parsed.stream, "cancelled": cancelled}),
            );
            to_value(CancelResult {
                trace_id,
                cancelled,
            })
        }
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method '{other}'"),
        )
        .with_hint("run `media-hub schema` to list audio.* methods")),
    }
}
