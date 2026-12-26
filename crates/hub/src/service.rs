//! Shared daemon state: config, event store, trace/session ids, broadcast.

use crate::audio::AudioService;
use crate::config::{load_config, Config, ConfigError};
use crate::doctor;
use crate::paths::RuntimePaths;
use crate::{NAME, VERSION};
use media_hub_protocol::*;
use media_hub_store::{Store, StoreError};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, watch};

pub const EVENT_BROADCAST_CAPACITY: usize = 256;

/// Current Unix epoch time in milliseconds.
pub fn now_wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Shared daemon state used by the RPC server and the CLI `serve` loop.
pub struct Service {
    pub started: Instant,
    pub started_wall: u64,
    pub paths: RuntimePaths,
    config: RwLock<Config>,
    config_exists: AtomicBool,
    store: Mutex<Store>,
    next_trace: AtomicU64,
    next_session: AtomicU64,
    events_tx: broadcast::Sender<Event>,
    shutdown_tx: watch::Sender<bool>,
    requests_total: AtomicU64,
    errors_total: AtomicU64,
    subscribers: AtomicU64,
    audio: Arc<AudioService>,
}

impl Service {
    pub fn new(
        paths: RuntimePaths,
        config: Config,
        config_exists: bool,
    ) -> Result<Arc<Self>, StoreError> {
        let started_wall = now_wall_ms();
        let store = Store::open(
            &paths.state_dir,
            "hub",
            config.hub.ring_capacity,
            started_wall,
        )?;
        let (events_tx, _) = broadcast::channel(EVENT_BROADCAST_CAPACITY);
        let (shutdown_tx, _) = watch::channel(false);
        let audio = AudioService::start(&config, started_wall);
        let startup = audio.startup_info().clone();
        let service = Arc::new(Self {
            started: Instant::now(),
            started_wall,
            paths,
            config: RwLock::new(config),
            config_exists: AtomicBool::new(config_exists),
            store: Mutex::new(store),
            next_trace: AtomicU64::new(0),
            next_session: AtomicU64::new(0),
            events_tx,
            shutdown_tx,
            requests_total: AtomicU64::new(0),
            errors_total: AtomicU64::new(0),
            subscribers: AtomicU64::new(0),
            audio,
        });
        service.record_event(
            KIND_AUDIO_STARTED,
            None,
            None,
            json!({
                "requested_backend": startup.requested_backend,
                "backend": startup.backend,
                "simulated": startup.simulated,
                "detail": startup.detail,
                "fallback_error": startup.fallback_error,
            }),
        );
        Ok(service)
    }

    /// The shared audio plane service.
    pub fn audio(&self) -> &Arc<AudioService> {
        &self.audio
    }

    pub fn config(&self) -> Config {
        self.config
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn config_exists(&self) -> bool {
        self.config_exists.load(Ordering::Relaxed)
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<Event> {
        self.events_tx.subscribe()
    }

    pub fn shutdown_receiver(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn request_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Mint a fresh trace id (unique per process run).
    pub fn mint_trace_id(&self) -> TraceId {
        let n = self.next_trace.fetch_add(1, Ordering::Relaxed) + 1;
        TraceId::new(format!("tr-{:x}-{:04x}", std::process::id(), n))
    }

    /// Mint a fresh session id.
    pub fn mint_session_id(&self) -> SessionId {
        let n = self.next_session.fetch_add(1, Ordering::Relaxed) + 1;
        SessionId::new(format!("s-{:04x}", n))
    }

    /// Append an event to the durable log and the ring, and broadcast it to
    /// live subscribers.
    pub fn record_event(
        &self,
        kind: &str,
        trace_id: Option<TraceId>,
        session_id: Option<SessionId>,
        payload: Value,
    ) -> Event {
        let event = Event {
            ts_mono_ms: self.started.elapsed().as_millis() as u64,
            ts_wall: now_wall_ms(),
            session_id,
            turn_id: None,
            generation: 0,
            trace_id,
            kind: kind.to_owned(),
            payload,
        };
        {
            let mut store = self
                .store
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Err(err) = store.append(event.clone()) {
                tracing::error!(%err, kind, "failed to append event to the event log");
            }
        }
        // Receivers may be zero; that is fine.
        let _ = self.events_tx.send(event.clone());
        event
    }

    pub fn recent_events(&self, limit: usize) -> Vec<Event> {
        let store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.recent(limit)
    }

    pub fn trace(&self, trace_id: &TraceId) -> Vec<Event> {
        let store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.trace(trace_id)
    }

    pub fn last_trace(&self) -> Option<(TraceId, Vec<Event>)> {
        let store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.last_trace()
    }

    pub fn event_total(&self) -> u64 {
        let store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.total()
    }

    pub fn ring_len(&self) -> usize {
        let store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.len()
    }

    pub fn ring_capacity(&self) -> usize {
        let store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.capacity()
    }

    pub fn log_path(&self) -> std::path::PathBuf {
        let store = self
            .store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.path().to_path_buf()
    }

    pub fn note_request(&self) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_error(&self) {
        self.errors_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_subscriber_added(&self) {
        self.subscribers.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_subscriber_removed(&self) {
        let _ = self
            .subscribers
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                Some(n.saturating_sub(1))
            });
    }

    pub fn subscriber_count(&self) -> u64 {
        self.subscribers.load(Ordering::Relaxed)
    }

    pub fn version_result(&self) -> VersionResult {
        VersionResult {
            name: NAME.to_owned(),
            version: VERSION.to_owned(),
            rpc_protocol: RPC_PROTOCOL.to_owned(),
            surface_protocol: SURFACE_PROTOCOL.to_owned(),
            event_schema_version: EVENT_SCHEMA_VERSION,
        }
    }

    pub fn describe_result(&self) -> DescribeResult {
        DescribeResult {
            name: NAME.to_owned(),
            version: VERSION.to_owned(),
            rpc_protocol: RPC_PROTOCOL.to_owned(),
            surface_protocol: SURFACE_PROTOCOL.to_owned(),
            event_schema_version: EVENT_SCHEMA_VERSION,
            methods: method_schemas(),
            notes: vec![
                "M1: audio plane ready (PipeWire or simulated backend, logical graph, mixer, ducking, taps, monitor, PTT capture/append/cancel)".to_owned(),
                "M2: models plane ready (Loom HTTP clients, role registry, models.* RPC, OpenCode chat adapter); signal, session, and agents remain stubs until M3-M5".to_owned(),
                "Event log is JSONL at <state_dir>/sessions/<YYYY-MM-DD>/hub.jsonl with a log_header first line".to_owned(),
                "The daemon does not load models itself; config binds roles to loopback/unix Loom endpoints".to_owned(),
            ],
        }
    }

    fn subsystems(&self) -> Vec<SubsystemStatus> {
        let startup = self.audio.startup_info();
        let audio_state = if startup.simulated
            && startup.requested_backend == "pipewire"
            && startup.fallback_error.is_some()
        {
            "unavailable"
        } else {
            "ready"
        };
        vec![
            SubsystemStatus {
                name: "audio".into(),
                state: audio_state.into(),
                detail: format!("{} backend: {}", startup.backend, startup.detail),
            },
            SubsystemStatus {
                name: "signal".into(),
                state: "stub".into(),
                detail: "deterministic local analyzers and observation producers arrive in M3/M4"
                    .into(),
            },
            SubsystemStatus {
                name: "models".into(),
                state: if self.config().models.roles.is_empty() {
                    "stub".into()
                } else {
                    "ready".into()
                },
                detail: {
                    let config = self.config();
                    if config.models.roles.is_empty() {
                        "no model roles configured (bind [models.roles.<role>])".into()
                    } else {
                        let roles: Vec<String> = config
                            .models
                            .roles
                            .iter()
                            .map(|(role, binding)| format!("{role}={}", binding.deployment))
                            .collect();
                        format!("{} role(s): {}", roles.len(), roles.join(", "))
                    }
                },
            },
            SubsystemStatus {
                name: "session".into(),
                state: "stub".into(),
                detail: "turn controller arrives in M3; decision templates in M4".into(),
            },
            SubsystemStatus {
                name: "agents".into(),
                state: "stub".into(),
                detail: "companion session and OpenCode adapter arrive in M5".into(),
            },
        ]
    }

    pub fn status_result(&self) -> StatusResult {
        StatusResult {
            name: NAME.to_owned(),
            version: VERSION.to_owned(),
            pid: std::process::id(),
            uptime_ms: self.started.elapsed().as_millis() as u64,
            started_wall: self.started_wall,
            socket_path: self.paths.socket_path.display().to_string(),
            state_dir: self.paths.state_dir.display().to_string(),
            config_path: self.paths.config_path.display().to_string(),
            config_exists: self.config_exists(),
            log_path: self.log_path().display().to_string(),
            event_count: self.event_total(),
            ring_len: self.ring_len() as u64,
            subsystems: self.subsystems(),
        }
    }

    pub fn doctor_report(&self) -> DoctorReport {
        let config = self.config();
        doctor::service_report(
            &self.paths,
            &config,
            self.config_exists(),
            self.event_total(),
            &self.log_path(),
            self.subscriber_count(),
            self.audio.startup_info(),
        )
    }

    pub fn config_get_result(&self) -> ConfigGetResult {
        ConfigGetResult {
            path: self.paths.config_path.display().to_string(),
            exists: self.config_exists(),
            config: serde_json::to_value(self.config()).unwrap_or(Value::Null),
        }
    }

    pub fn metrics_text(&self) -> String {
        let audio = self
            .audio
            .with_engine(|engine| Ok(engine.status_result()))
            .ok();
        let (quanta, frames, clips, captured, content_frames, simulated) = audio
            .as_ref()
            .map(|status| {
                (
                    status.counters.quanta_rendered,
                    status.counters.frames_rendered,
                    status.counters.clips_played,
                    status.counters.samples_captured,
                    status.counters.content_frames_received,
                    u8::from(status.simulated),
                )
            })
            .unwrap_or((0, 0, 0, 0, 0, 1));
        format!(
            "media_hub_uptime_ms {}\nmedia_hub_started_wall {}\nmedia_hub_events_total {}\nmedia_hub_events_ring {}\nmedia_hub_events_ring_capacity {}\nmedia_hub_rpc_requests_total {}\nmedia_hub_rpc_errors_total {}\nmedia_hub_event_subscribers {}\nmedia_hub_audio_simulated {simulated}\nmedia_hub_audio_quanta_rendered {quanta}\nmedia_hub_audio_frames_rendered {frames}\nmedia_hub_audio_clips_played {clips}\nmedia_hub_audio_samples_captured {captured}\nmedia_hub_audio_content_frames_received {content_frames}\n",
            self.started.elapsed().as_millis(),
            self.started_wall,
            self.event_total(),
            self.ring_len(),
            self.ring_capacity(),
            self.requests_total.load(Ordering::Relaxed),
            self.errors_total.load(Ordering::Relaxed),
            self.subscriber_count(),
        )
    }

    /// Reload `config.toml`, validate, and apply. On failure the previous
    /// config stays active and a `system.reload_failed` event is recorded.
    pub fn reload_config(&self) -> Result<ReloadResult, ConfigError> {
        let path = self.paths.config_path.display().to_string();
        match load_config(&self.paths.config_path, false) {
            Ok(loaded) => {
                {
                    let mut config = self
                        .config
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    *config = loaded.config.clone();
                }
                self.config_exists.store(loaded.exists, Ordering::Relaxed);
                let trace_id = self.mint_trace_id();
                self.record_event(
                    KIND_SYSTEM_RELOAD,
                    Some(trace_id.clone()),
                    None,
                    json!({"path": path, "exists": loaded.exists}),
                );
                Ok(ReloadResult {
                    reloaded: true,
                    path,
                    trace_id,
                })
            }
            Err(err) => {
                let trace_id = self.mint_trace_id();
                self.record_event(
                    KIND_SYSTEM_RELOAD_FAILED,
                    Some(trace_id),
                    None,
                    json!({"path": path, "error": err.to_string()}),
                );
                Err(err)
            }
        }
    }
}
