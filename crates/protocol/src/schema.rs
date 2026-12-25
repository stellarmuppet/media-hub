//! Discovery schema for `mh.rpc.v1` methods.

use crate::results::MethodSchema;
use crate::rpc::methods;

/// All RPC methods registered by the M0 daemon.
pub fn method_schemas() -> Vec<MethodSchema> {
    let schema = |name: &str, summary: &str, mutating: bool| MethodSchema {
        name: name.to_owned(),
        summary: summary.to_owned(),
        mutating,
    };
    vec![
        schema(
            methods::SYSTEM_VERSION,
            "Return daemon name/version and protocol versions",
            false,
        ),
        schema(
            methods::SYSTEM_DESCRIBE,
            "Return capability snapshot: versions, method schemas, notes",
            false,
        ),
        schema(
            methods::SYSTEM_STATUS,
            "Return daemon status: pid, uptime, paths, event counts, subsystems",
            false,
        ),
        schema(
            methods::SYSTEM_DOCTOR,
            "Run health checks (config, socket, state, Loom readiness, roles)",
            false,
        ),
        schema(
            methods::SYSTEM_METRICS,
            "Return text-format counters and gauges",
            false,
        ),
        schema(
            methods::SYSTEM_CONFIG_GET,
            "Return the active configuration and its file path",
            false,
        ),
        schema(
            methods::SYSTEM_RELOAD,
            "Reload and validate config.toml; returns a trace_id",
            true,
        ),
        schema(
            methods::SYSTEM_SHUTDOWN,
            "Ask the daemon to shut down gracefully; returns a trace_id",
            true,
        ),
        schema(
            methods::EVENTS_SUBSCRIBE,
            "Subscribe this connection to `event` notifications (optional kinds filter)",
            false,
        ),
        schema(
            methods::EVENTS_UNSUBSCRIBE,
            "Stop `event` notifications on this connection",
            false,
        ),
        schema(
            methods::EVENTS_RECENT,
            "Return the most recent events from the in-memory ring (params: limit)",
            false,
        ),
        schema(
            methods::TRACE_GET,
            "Return events recorded for a trace id (params: trace_id)",
            false,
        ),
        schema(
            methods::TRACE_LAST,
            "Return events for the most recent trace id",
            false,
        ),
        schema(
            methods::TRACE_FOLLOW,
            "Return a trace snapshot for polling (params: optional trace_id)",
            false,
        ),
        schema(
            methods::AUDIO_STATUS,
            "Return audio plane status: backend, timeline, devices, buses, streams, links, duck rules, monitor",
            false,
        ),
        schema(
            methods::AUDIO_DEVICES,
            "List discovered audio sources/sinks and the content sink name",
            false,
        ),
        schema(
            methods::AUDIO_GRAPH,
            "Return the logical audio graph snapshot (buses, streams, links, taps, duck rules)",
            false,
        ),
        schema(
            methods::AUDIO_LINK,
            "Add a graph link (params: from, to); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_UNLINK,
            "Remove a graph link (params: from, to); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_GAIN,
            "Set or adjust stream/bus gain in dB (params: target, db, optional delta); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_MUTE,
            "Mute or unmute a stream/bus (params: target, optional muted); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_DUCK_LIST,
            "List duck rules with current applied attenuation",
            false,
        ),
        schema(
            methods::AUDIO_DUCK_ADD,
            "Add a duck rule (params: when, target, db, optional id/attack_ms/release_ms); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_DUCK_REMOVE,
            "Remove a duck rule by id (params: id); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_TAP_ADD,
            "Add a non-destructive tap on a source/stream/bus (params: target, name, optional ring_ms); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_TAP_REMOVE,
            "Remove a tap by name (params: name); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_RECORD,
            "Record mono 48 kHz WAV from a source or tap (params: source, seconds, out); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_PLAY,
            "Play a WAV file on a named stream (params: file, optional stream/class/urgent); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_MONITOR_START,
            "Start live level metering on a source (params: optional source); returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_MONITOR_STOP,
            "Stop metering and return the level summary; returns a trace_id",
            true,
        ),
        schema(
            methods::AUDIO_CONTENT_STATUS,
            "Return virtual content sink/bus status, queued audio, and current ducking",
            false,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn schema_has_unique_nonempty_methods() {
        let schemas = method_schemas();
        assert!(schemas.len() >= 14);
        let mut seen = BTreeSet::new();
        for method in &schemas {
            assert!(
                method.name.starts_with("system.")
                    || method.name.starts_with("events.")
                    || method.name.starts_with("trace.")
                    || method.name.starts_with("audio.")
            );
            assert!(!method.summary.is_empty());
            assert!(
                seen.insert(method.name.clone()),
                "duplicate {}",
                method.name
            );
        }
        assert!(schemas.iter().filter(|m| m.mutating).count() >= 14);
        assert_eq!(
            schemas
                .iter()
                .filter(|m| m.name.starts_with("audio."))
                .count(),
            17
        );
    }
}
