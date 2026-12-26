//! Deterministic audio engine: logical graph runtime, mixer with
//! sample-accurate envelopes/ducking/arbitration, timeline, taps, monitor,
//! recording requests, and content-sink feeding.
//!
//! The engine is pure and synchronous: callers drive `render_quantum_into`
//! (the hub's real-time-adjacent engine thread in PipeWire mode, or directly
//! in simulated mode/tests). All scratch buffers are preallocated; render
//! never needs a lock or I/O.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use media_hub_protocol::audio::{
    AudioCounters, AudioStatusResult, ContentStatusResult, DevicesResult, DuckAddParams,
    DuckListResult, DuckRemoveParams, DuckRuleInfo, GainResult, GraphSnapshot, MeterSample,
    MonitorStatus, MuteResult, StreamClass, TapInfo, TimelineInfo,
};

use crate::arbitration::{decide, ActiveClasses, Decision};
use crate::backend::{audio_format_info, BackendInfo, DeviceDirectory};
use crate::envelope::{amp_to_db, DbEnvelope, LinearFade, NODE_RAMP_MS, SILENCE_DB};
use crate::error::AudioError;
use crate::format::{
    convert_channels, CANONICAL_SAMPLE_RATE, CONTROL_QUANTUM_FRAMES, CONTROL_QUANTUM_FRAMES as Q,
};
use crate::graph::{DuckRule, Graph, TapSpec, CONTENT_SINK_STREAM};
use crate::ring::{AudioHistory, SpscRing};
use crate::signal_gen::measure_db;
use crate::wav::{read_wav, WavError};

/// Stereo interleaved samples per 10 ms quantum.
pub const QUANTUM_SAMPLES: usize = Q * 2;
/// Maximum stereo frames in the preemption/barge-in fade (50 ms).
pub const PREEMPT_FADE_FRAMES: u32 = 2_400;
/// Capture loudness threshold for a monitor quantum to count as active.
pub const MONITOR_ACTIVE_THRESHOLD_DB: f32 = -45.0;
/// Upper bound on pending content-sink audio (2 s stereo @ 48 kHz).
pub const CONTENT_BUFFER_MAX_FRAMES: usize = 96_000;
/// Prebuffer required before the content sink stream starts rendering
/// (8 engine quanta = 80 ms). Live PipeWire probes showed a virtual
/// `Audio/Sink` stream delivering ~2048-frame (42.7 ms) bursts while the
/// engine renders 10 ms quanta (and may top up 2 quanta per tick after
/// playback drains); without a ~80 ms cushion the content stream would
/// zero-pad periodic gaps (audible chopping/static).
pub const CONTENT_PREBUFFER_FRAMES: usize = 8 * Q;

/// Configuration a duck rule starts with (from config.toml or RPC).
#[derive(Debug, Clone, PartialEq)]
pub struct DuckRuleConfig {
    pub id: Option<String>,
    pub when: StreamClass,
    pub target: String,
    pub db: f32,
    pub attack_ms: u32,
    pub release_ms: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioEngineConfig {
    pub content_sink_name: String,
    pub pre_roll_ms: u32,
    pub duck_rules: Vec<DuckRuleConfig>,
}

impl Default for AudioEngineConfig {
    fn default() -> Self {
        Self {
            content_sink_name: "media_hub.content".to_owned(),
            pre_roll_ms: 400,
            duck_rules: Vec::new(),
        }
    }
}

/// Result of requesting clip playback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayRequest {
    pub clip_id: u64,
    pub stream: String,
    pub frames: u64,
    pub duration_ms: u64,
    pub queued: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipStatus {
    Queued,
    Active,
    Finished,
    Cancelled,
}

impl ClipStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, ClipStatus::Finished | ClipStatus::Cancelled)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ClipStatus::Queued => "queued",
            ClipStatus::Active => "active",
            ClipStatus::Finished => "finished",
            ClipStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveClip {
    clip_id: u64,
    class: StreamClass,
    samples: Vec<f32>,
    total_frames: u64,
    pos: u64,
    fade: Option<LinearFade>,
    cancel_after_fade: bool,
}

#[derive(Debug, Clone)]
struct QueuedClip {
    id: u64,
    stream: String,
    class: StreamClass,
    samples: Vec<f32>,
    frames: u64,
    urgent: bool,
}

#[derive(Debug, Clone)]
struct RecordRequest {
    id: u64,
    target_frames: usize,
    samples: Vec<f32>,
    done: bool,
}

#[derive(Debug, Clone)]
struct MonitorState {
    active: bool,
    source: Option<String>,
    frames: u64,
    quanta: u64,
    active_quanta: u64,
    sum_sq: f64,
    peak_db: f32,
    peak_hold_db: f32,
    recent: VecDeque<MeterSample>,
    partial: Vec<f32>,
}

impl MonitorState {
    fn new() -> Self {
        Self {
            active: false,
            source: None,
            frames: 0,
            quanta: 0,
            active_quanta: 0,
            sum_sq: 0.0,
            peak_db: SILENCE_DB,
            peak_hold_db: SILENCE_DB,
            recent: VecDeque::new(),
            partial: Vec::new(),
        }
    }

    fn reset(&mut self, source: Option<String>) {
        self.active = true;
        self.source = source;
        self.frames = 0;
        self.quanta = 0;
        self.active_quanta = 0;
        self.sum_sq = 0.0;
        self.peak_db = SILENCE_DB;
        self.peak_hold_db = SILENCE_DB;
        self.recent.clear();
        self.partial.clear();
    }

    fn status(&self) -> MonitorStatus {
        let rms_db = if self.frames == 0 {
            SILENCE_DB
        } else {
            amp_to_db((self.sum_sq / self.frames as f64).sqrt() as f32)
        };
        MonitorStatus {
            active: self.active,
            source: self.source.clone(),
            frames: self.frames,
            quanta: self.quanta,
            active_quanta: self.active_quanta,
            rms_db,
            peak_db: self.peak_db,
            peak_hold_db: self.peak_hold_db,
            recent: self.recent.iter().cloned().collect(),
        }
    }

    fn observe_quantum(&mut self, chunk: &[f32]) {
        let (rms_db, peak_db) = measure_db(chunk);
        let start_frame = self.frames;
        let active = peak_db > MONITOR_ACTIVE_THRESHOLD_DB;
        self.frames += chunk.len() as u64;
        self.quanta += 1;
        if active {
            self.active_quanta += 1;
        }
        let sum_sq: f64 = chunk
            .iter()
            .map(|&s| {
                let s = if s.is_finite() { s as f64 } else { 0.0 };
                s * s
            })
            .sum();
        self.sum_sq += sum_sq;
        self.peak_db = self.peak_db.max(peak_db);
        self.peak_hold_db = self.peak_hold_db.max(peak_db);
        self.recent.push_back(MeterSample {
            frame: start_frame,
            rms_db,
            peak_db,
            active,
        });
        while self.recent.len() > 32 {
            self.recent.pop_front();
        }
    }
}

fn class_index(class: StreamClass) -> usize {
    match class {
        StreamClass::Response => 0,
        StreamClass::Sfx => 1,
        StreamClass::Content => 2,
        StreamClass::Announcement => 3,
    }
}

fn infer_class(stream_name: &str) -> StreamClass {
    let lowered = stream_name.to_ascii_lowercase();
    if lowered.starts_with("content.") || lowered == "content" {
        StreamClass::Content
    } else if lowered.starts_with("sfx.") || lowered == "sfx" {
        StreamClass::Sfx
    } else if lowered.starts_with("announcement.") || lowered.starts_with("announce.") {
        StreamClass::Announcement
    } else {
        StreamClass::Response
    }
}

/// Full audio-plane state (owned behind a mutex by the hub).
pub struct AudioEngine {
    backend: BackendInfo,
    content_sink_name: String,
    content_exported: bool,
    devices: DeviceDirectory,
    graph: Graph,
    frame: u64,
    started_wall_ms: u64,
    pre_roll_frames: usize,

    // Routing/runtime caches (rebuilt on structural graph mutations).
    bus_names: Vec<String>,
    bus_index: BTreeMap<String, usize>,
    bus_order: Vec<usize>,
    bus_buf: Vec<f32>,

    active: BTreeMap<String, ActiveClip>,
    queued: VecDeque<QueuedClip>,
    clip_status: BTreeMap<u64, ClipStatus>,
    next_clip_id: u64,

    node_envs: BTreeMap<String, DbEnvelope>,
    duckers: BTreeMap<String, DbEnvelope>,
    rule_amps: Vec<[f32; Q]>,
    rule_active: Vec<bool>,
    rule_current_db: Vec<f32>,

    stream_buf: Vec<f32>,
    env_buf: [f32; Q],

    taps: BTreeMap<String, AudioHistory>,
    tap_channels: BTreeMap<String, u16>,

    content_buffer: VecDeque<f32>,
    content_stream_active: bool,
    content_frames_received: u64,
    content_dropped_frames: u64,
    playback_underruns: Arc<AtomicU64>,

    monitor: MonitorState,
    pre_roll: AudioHistory,
    capture_meter_rms_db: f32,
    capture_meter_peak_db: f32,
    capture_frames: u64,

    record_requests: Vec<RecordRequest>,
    next_record_id: u64,

    counters: AudioCounters,
}

impl AudioEngine {
    pub fn new(
        config: AudioEngineConfig,
        backend: BackendInfo,
        devices: DeviceDirectory,
        content_exported: bool,
        started_wall_ms: u64,
    ) -> Result<Self, AudioError> {
        let mut graph = Graph::with_defaults();
        // Resolve configured duck-rule targets against the default graph.
        let probe_devices = devices.clone();
        for rule in &config.duck_rules {
            let target = Probe {
                graph: &graph,
                devices: &probe_devices,
            }
            .resolve_mix_target(&rule.target)?;
            let id = match &rule.id {
                Some(id) if !id.trim().is_empty() => {
                    if graph.duck_rules.iter().any(|r| r.id == *id) {
                        return Err(AudioError::invalid(format!(
                            "duplicate duck rule id '{id}'"
                        )));
                    }
                    id.clone()
                }
                _ => graph.next_duck_id(),
            };
            validate_duck_values(rule.db, rule.attack_ms, rule.release_ms)?;
            graph.duck_rules.push(DuckRule {
                id,
                when: rule.when,
                target,
                db: rule.db,
                attack_ms: rule.attack_ms,
                release_ms: rule.release_ms,
            });
        }
        let mut node_envs = BTreeMap::new();
        for name in graph.buses.keys().chain(graph.streams.keys()) {
            node_envs.insert(
                name.clone(),
                DbEnvelope::new(0.0, NODE_RAMP_MS, NODE_RAMP_MS, CANONICAL_SAMPLE_RATE),
            );
        }
        let pre_roll_frames =
            (config.pre_roll_ms as usize) * (CANONICAL_SAMPLE_RATE as usize / 1000);
        let mut engine = Self {
            backend,
            content_sink_name: config.content_sink_name,
            content_exported,
            devices,
            graph,
            frame: 0,
            started_wall_ms,
            pre_roll_frames: pre_roll_frames.max(1),
            bus_names: Vec::new(),
            bus_index: BTreeMap::new(),
            bus_order: Vec::new(),
            bus_buf: Vec::new(),
            active: BTreeMap::new(),
            queued: VecDeque::new(),
            clip_status: BTreeMap::new(),
            next_clip_id: 1,
            node_envs,
            duckers: BTreeMap::new(),
            rule_amps: Vec::new(),
            rule_active: Vec::new(),
            rule_current_db: Vec::new(),
            stream_buf: vec![0.0; QUANTUM_SAMPLES],
            env_buf: [1.0; Q],
            taps: BTreeMap::new(),
            tap_channels: BTreeMap::new(),
            content_buffer: VecDeque::new(),
            content_stream_active: false,
            content_frames_received: 0,
            content_dropped_frames: 0,
            playback_underruns: Arc::new(AtomicU64::new(0)),
            monitor: MonitorState::new(),
            pre_roll: AudioHistory::new(1, pre_roll_frames.max(1)),
            capture_meter_rms_db: SILENCE_DB,
            capture_meter_peak_db: SILENCE_DB,
            capture_frames: 0,
            record_requests: Vec::new(),
            next_record_id: 1,
            counters: AudioCounters {
                quanta_rendered: 0,
                frames_rendered: 0,
                clips_played: 0,
                samples_captured: 0,
                content_frames_received: 0,
                playback_underruns: 0,
            },
        };
        engine.rebuild_routing();
        engine.rebuild_duck_scratch();
        Ok(engine)
    }

    pub fn backend_info(&self) -> &BackendInfo {
        &self.backend
    }

    pub fn backend(&self) -> &BackendInfo {
        &self.backend
    }

    pub fn content_sink_name(&self) -> &str {
        &self.content_sink_name
    }

    pub fn timeline_frame(&self) -> u64 {
        self.frame
    }

    pub fn pre_roll_frames(&self) -> usize {
        self.pre_roll_frames
    }

    /// Attach the PipeWire playback underrun counter (shown in status/metrics).
    pub fn set_playback_underruns(&mut self, counter: Arc<AtomicU64>) {
        self.playback_underruns = counter;
    }

    // ----- resolution helpers -------------------------------------------------

    fn resolve_mix_target(&self, raw: &str) -> Result<String, AudioError> {
        Probe {
            graph: &self.graph,
            devices: &self.devices,
        }
        .resolve_mix_target(raw)
    }

    fn resolve_tap_target(&self, raw: &str) -> Result<String, AudioError> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(AudioError::invalid("tap target must not be empty"));
        }
        if let Some(rest) = s.strip_prefix("source:") {
            if let Some(dev) = self.devices.find_source(rest) {
                return Ok(format!("source:{}", dev.id));
            }
            return Err(AudioError::not_found(format!(
                "unknown source device '{rest}'"
            )));
        }
        if let Some(rest) = s.strip_prefix("stream:") {
            let target = format!("stream:{rest}");
            if self.graph.streams.contains_key(&target) {
                return Ok(target);
            }
            return Err(AudioError::not_found(format!("unknown stream '{target}'")));
        }
        if let Some(rest) = s.strip_prefix("bus:") {
            let target = format!("bus:{rest}");
            if self.graph.buses.contains_key(&target) {
                return Ok(target);
            }
            return Err(AudioError::not_found(format!("unknown bus '{target}'")));
        }
        if s.starts_with("sink:") || s.starts_with("tap:") {
            return Err(AudioError::invalid(format!(
                "cannot tap '{raw}': taps attach to a source, stream, or bus"
            )));
        }
        if self.graph.streams.contains_key(&format!("stream:{s}")) {
            return Ok(format!("stream:{s}"));
        }
        if self.graph.buses.contains_key(&format!("bus:{s}")) {
            return Ok(format!("bus:{s}"));
        }
        if let Some(dev) = self.devices.find_source(s) {
            return Ok(format!("source:{}", dev.id));
        }
        Err(AudioError::not_found(format!(
            "unknown tap target '{raw}' (expected a source, stream, or bus)"
        )))
    }

    /// Validate a source reference (device id, name, or `source:` prefix).
    pub fn validate_source(&self, raw: &str) -> Result<String, AudioError> {
        self.resolve_source_ref(raw)
    }

    fn resolve_source_ref(&self, raw: &str) -> Result<String, AudioError> {
        let s = raw.trim();
        let bare = s.strip_prefix("source:").unwrap_or(s);
        if let Some(dev) = self.devices.find_source(bare) {
            return Ok(format!("source:{}", dev.id));
        }
        Err(AudioError::not_found(format!(
            "unknown audio source '{raw}' (try `media-hub audio devices`)"
        )))
    }

    // ----- structural rebuilds ------------------------------------------------

    fn rebuild_routing(&mut self) {
        self.bus_names = self.graph.buses.keys().cloned().collect();
        self.bus_index = self
            .bus_names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.clone(), i))
            .collect();
        // Kahn topological sort over bus -> bus links.
        let n = self.bus_names.len();
        let mut indegree = vec![0usize; n];
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (from, to) in &self.graph.links {
            if let (Some(&fi), Some(&ti)) = (self.bus_index.get(from), self.bus_index.get(to)) {
                if fi != ti {
                    edges[fi].push(ti);
                    indegree[ti] += 1;
                }
            }
        }
        let mut ready: VecDeque<usize> = (0..n).filter(|&i| indegree[i] == 0).collect();
        let mut order = Vec::with_capacity(n);
        while let Some(i) = ready.pop_front() {
            order.push(i);
            for &j in &edges[i] {
                indegree[j] -= 1;
                if indegree[j] == 0 {
                    ready.push_back(j);
                }
            }
        }
        if order.len() < n {
            // Should be impossible (cycles are rejected on link), keep safe.
            for i in 0..n {
                if !order.contains(&i) {
                    order.push(i);
                }
            }
        }
        self.bus_order = order;
        self.bus_buf.resize(n * QUANTUM_SAMPLES, 0.0);
    }

    fn rebuild_duck_scratch(&mut self) {
        let mut new_duckers = BTreeMap::new();
        for rule in &self.graph.duck_rules {
            let env = self.duckers.remove(&rule.id).unwrap_or_else(|| {
                DbEnvelope::new(
                    0.0,
                    rule.attack_ms as f32,
                    rule.release_ms as f32,
                    CANONICAL_SAMPLE_RATE,
                )
            });
            new_duckers.insert(rule.id.clone(), env);
        }
        self.duckers = new_duckers;
        self.rule_amps = vec![[1.0; Q]; self.graph.duck_rules.len()];
        self.rule_active = vec![false; self.graph.duck_rules.len()];
        self.rule_current_db = vec![0.0; self.graph.duck_rules.len()];
    }

    // ----- graph mutations ----------------------------------------------------

    pub fn link(&mut self, from: &str, to: &str) -> Result<LinkResult2, AudioError> {
        let probe = Probe {
            graph: &self.graph,
            devices: &self.devices,
        };
        let from_ref = probe.resolve_link_endpoint(from, false)?;
        let to_ref = probe.resolve_link_endpoint(to, true)?;
        let from_kind = ref_kind(&from_ref);
        let to_kind = ref_kind(&to_ref);
        let allowed = matches!(
            (from_kind, to_kind),
            (RefKind::Stream, RefKind::Bus)
                | (RefKind::Bus, RefKind::Bus)
                | (RefKind::Bus, RefKind::Sink)
                | (RefKind::Source, RefKind::Stream)
        );
        if !allowed {
            return Err(AudioError::invalid(format!(
                "cannot link {from_ref} -> {to_ref}; allowed: stream -> bus, bus -> bus, bus -> sink, source -> stream"
            )));
        }
        if from_kind == RefKind::Bus && to_kind == RefKind::Bus {
            if from_ref == to_ref {
                return Err(AudioError::invalid("cannot link a bus to itself"));
            }
            if self.bus_reachable(&to_ref, &from_ref) {
                return Err(AudioError::invalid(format!(
                    "linking {from_ref} -> {to_ref} would create a bus cycle"
                )));
            }
        }
        let edge = (from_ref.clone(), to_ref.clone());
        if !self.graph.links.insert(edge) {
            return Err(AudioError::conflict(format!(
                "link {from_ref} -> {to_ref} already exists"
            )));
        }
        if from_kind == RefKind::Bus || to_kind == RefKind::Bus {
            self.rebuild_routing();
        }
        Ok(LinkResult2 {
            from: from_ref,
            to: to_ref,
        })
    }

    pub fn unlink(&mut self, from: &str, to: &str) -> Result<LinkResult2, AudioError> {
        let probe = Probe {
            graph: &self.graph,
            devices: &self.devices,
        };
        let from_ref = probe.resolve_link_endpoint(from, false)?;
        let to_ref = probe.resolve_link_endpoint(to, true)?;
        if !self.graph.links.remove(&(from_ref.clone(), to_ref.clone())) {
            return Err(AudioError::not_found(format!(
                "no link {from_ref} -> {to_ref}"
            )));
        }
        self.rebuild_routing();
        Ok(LinkResult2 {
            from: from_ref,
            to: to_ref,
        })
    }

    fn bus_reachable(&self, start: &str, goal: &str) -> bool {
        let mut stack = vec![start.to_owned()];
        let mut seen = BTreeSet::new();
        while let Some(current) = stack.pop() {
            if current == goal {
                return true;
            }
            if !seen.insert(current.clone()) {
                continue;
            }
            for (from, to) in &self.graph.links {
                if from == &current && to.starts_with("bus:") {
                    stack.push(to.clone());
                }
            }
        }
        false
    }

    pub fn gain(&mut self, target: &str, db: f32, delta: bool) -> Result<GainResult, AudioError> {
        if !db.is_finite() || !(-80.0..=24.0).contains(&db) {
            return Err(AudioError::invalid(
                "gain must be finite and within -80..=24 dB",
            ));
        }
        let target_ref = self.resolve_mix_target(target)?;
        let (gain_db, effective) = {
            let state = self
                .node_state_mut(&target_ref)
                .ok_or_else(|| AudioError::not_found(format!("unknown target '{target}'")))?;
            state.gain_db = if delta {
                (state.gain_db + db).clamp(-80.0, 24.0)
            } else {
                db
            };
            let effective = if state.muted {
                SILENCE_DB
            } else {
                state.gain_db
            };
            (state.gain_db, effective)
        };
        if let Some(env) = self.node_envs.get_mut(&target_ref) {
            env.set_target(effective);
        }
        Ok(GainResult {
            trace_id: media_hub_protocol::TraceId::new(""),
            target: target_ref,
            gain_db,
        })
    }

    pub fn mute(&mut self, target: &str, muted: bool) -> Result<MuteResult, AudioError> {
        let target_ref = self.resolve_mix_target(target)?;
        let state = self
            .node_state_mut(&target_ref)
            .expect("resolved node exists");
        state.muted = muted;
        let effective = if muted { SILENCE_DB } else { state.gain_db };
        if let Some(env) = self.node_envs.get_mut(&target_ref) {
            env.set_target(effective);
        }
        Ok(MuteResult {
            trace_id: media_hub_protocol::TraceId::new(""),
            target: target_ref,
            muted,
        })
    }

    fn node_state_mut(&mut self, target_ref: &str) -> Option<&mut crate::graph::NodeState> {
        // `gain` resolves then mutates; this helper tolerates both canonical
        // and short names only for canonical refs (the public methods resolve
        // first). The second call with the raw name in `gain` is avoided by
        // computing from the resolved ref; keep this for canonical refs.
        if let Some(node) = self.graph.streams.get_mut(target_ref) {
            Some(&mut node.gain)
        } else {
            self.graph.buses.get_mut(target_ref)
        }
    }

    pub fn duck_list(&self) -> DuckListResult {
        DuckListResult {
            rules: self.duck_rule_infos(),
        }
    }

    pub fn duck_add(&mut self, params: &DuckAddParams) -> Result<DuckRuleInfo, AudioError> {
        let when = StreamClass::parse(&params.when).ok_or_else(|| {
            AudioError::invalid(format!(
                "unknown duck trigger class '{}' (use response, sfx, content, or announcement)",
                params.when
            ))
        })?;
        let attack_ms = params.attack_ms.unwrap_or(150);
        let release_ms = params.release_ms.unwrap_or(400);
        validate_duck_values(params.db, attack_ms, release_ms)?;
        let target = self.resolve_mix_target(&params.target)?;
        let id = match &params.id {
            Some(id) => {
                let id = id.trim().to_owned();
                if id.is_empty() || id.chars().any(char::is_whitespace) {
                    return Err(AudioError::invalid(
                        "duck rule id must be non-empty without whitespace",
                    ));
                }
                if self.graph.duck_rules.iter().any(|r| r.id == id) {
                    return Err(AudioError::conflict(format!(
                        "duck rule '{id}' already exists"
                    )));
                }
                id
            }
            None => self.graph.next_duck_id(),
        };
        self.graph.duck_rules.push(DuckRule {
            id: id.clone(),
            when,
            target: target.clone(),
            db: params.db,
            attack_ms,
            release_ms,
        });
        self.rebuild_duck_scratch();
        Ok(self.duck_rule_info_by_id(&id).expect("just added"))
    }

    pub fn duck_remove(&mut self, params: &DuckRemoveParams) -> Result<String, AudioError> {
        let Some(pos) = self.graph.duck_rules.iter().position(|r| r.id == params.id) else {
            return Err(AudioError::not_found(format!(
                "no duck rule '{}'",
                params.id
            )));
        };
        self.graph.duck_rules.remove(pos);
        self.rebuild_duck_scratch();
        Ok(params.id.clone())
    }

    pub fn tap_add(
        &mut self,
        target: &str,
        name: &str,
        ring_ms: Option<u32>,
    ) -> Result<TapInfo, AudioError> {
        let name = name.trim();
        if name.is_empty() || name.chars().any(|c| c.is_whitespace() || c == ':') {
            return Err(AudioError::invalid(
                "tap name must be non-empty without whitespace or ':'",
            ));
        }
        if self.graph.taps.contains_key(name) {
            return Err(AudioError::conflict(format!("tap '{name}' already exists")));
        }
        let ring_ms = ring_ms.unwrap_or(10_000);
        if !(10..=300_000).contains(&ring_ms) {
            return Err(AudioError::invalid(
                "tap ring_ms must be within 10..=300000",
            ));
        }
        let target_ref = self.resolve_tap_target(target)?;
        let channels: u16 = if target_ref.starts_with("source:") {
            1
        } else if let Some(stream) = self.graph.streams.get(&target_ref) {
            stream.channels
        } else {
            2
        };
        let capacity_frames = (ring_ms as usize) * (CANONICAL_SAMPLE_RATE as usize / 1000);
        self.graph.taps.insert(
            name.to_owned(),
            TapSpec {
                name: name.to_owned(),
                target: target_ref.clone(),
                ring_ms,
            },
        );
        self.taps.insert(
            name.to_owned(),
            AudioHistory::new(channels, capacity_frames),
        );
        self.tap_channels.insert(name.to_owned(), channels);
        Ok(self
            .tap_infos()
            .into_iter()
            .find(|t| t.name == name)
            .expect("just inserted"))
    }

    pub fn tap_remove(&mut self, name: &str) -> Result<String, AudioError> {
        let name = name.trim().strip_prefix("tap:").unwrap_or(name.trim());
        if self.graph.taps.remove(name).is_none() {
            return Err(AudioError::not_found(format!("no tap '{name}'")));
        }
        self.taps.remove(name);
        self.tap_channels.remove(name);
        Ok(name.to_owned())
    }

    // ----- playback / arbitration ---------------------------------------------

    fn active_classes(&self) -> ActiveClasses {
        let mut response = false;
        let mut announcement = false;
        for stream_ref in self.active.keys() {
            let Some(node) = self.graph.streams.get(stream_ref) else {
                continue;
            };
            if node.gain.muted {
                continue;
            }
            match node.class {
                StreamClass::Response => response = true,
                StreamClass::Announcement => announcement = true,
                _ => {}
            }
        }
        ActiveClasses {
            response,
            announcement,
        }
    }

    /// Request playback of a stereo 48 kHz clip on `stream` (bare name or
    /// `stream:` prefix). The clip is started or queued per arbitration.
    pub fn play_samples(
        &mut self,
        stream: &str,
        class: Option<StreamClass>,
        samples: Vec<f32>,
        urgent: bool,
    ) -> Result<PlayRequest, AudioError> {
        if samples.is_empty() || samples.len() % 2 != 0 {
            return Err(AudioError::invalid(
                "clip must be non-empty stereo interleaved F32 frames",
            ));
        }
        let bare = stream
            .trim()
            .strip_prefix("stream:")
            .unwrap_or(stream.trim());
        if bare.is_empty()
            || bare.contains(':')
            || bare.chars().any(|c| c.is_whitespace() || c == '/')
        {
            return Err(AudioError::invalid(format!(
                "invalid stream name '{stream}' (use e.g. sfx.chime or tts.response)"
            )));
        }
        let stream_ref = format!("stream:{bare}");
        if stream_ref == CONTENT_SINK_STREAM {
            return Err(AudioError::invalid(
                "stream:content.sink is reserved for the content sink",
            ));
        }
        if let Some(existing) = self.graph.streams.get(&stream_ref) {
            if let Some(requested) = class {
                if requested != existing.class {
                    return Err(AudioError::invalid(format!(
                        "stream {stream_ref} already exists with class {}",
                        existing.class
                    )));
                }
            }
        }
        let class = class
            .or_else(|| self.graph.streams.get(&stream_ref).map(|n| n.class))
            .unwrap_or_else(|| infer_class(bare));
        let created = self.graph.ensure_stream(
            &stream_ref,
            class,
            if class == StreamClass::Content { 2 } else { 1 },
            Vec::new(),
        );
        if created {
            self.graph.autolink_stream(&stream_ref);
            self.node_envs.insert(
                stream_ref.clone(),
                DbEnvelope::new(0.0, NODE_RAMP_MS, NODE_RAMP_MS, CANONICAL_SAMPLE_RATE),
            );
            self.rebuild_routing();
        }
        let class = self.graph.streams[&stream_ref].class;
        let frames = (samples.len() / 2) as u64;
        if self.active.contains_key(&stream_ref)
            || self.queued.iter().any(|q| q.stream == stream_ref)
        {
            return Err(AudioError::conflict(format!(
                "{stream_ref} already has an active or queued clip"
            )));
        }
        let decision = decide(class, urgent, &self.active_classes());
        if decision == Decision::Queue {
            let id = self.next_clip_id;
            self.next_clip_id += 1;
            self.clip_status.insert(id, ClipStatus::Queued);
            self.queued.push_back(QueuedClip {
                id,
                stream: stream_ref.clone(),
                class,
                samples,
                frames,
                urgent,
            });
            return Ok(PlayRequest {
                clip_id: id,
                stream: stream_ref,
                frames,
                duration_ms: frames * 1000 / CANONICAL_SAMPLE_RATE as u64,
                queued: true,
            });
        }
        if decision == Decision::PreemptThenPlay {
            self.preempt_blocking_clips();
        }
        let id = self.next_clip_id;
        self.next_clip_id += 1;
        self.active.insert(
            stream_ref.clone(),
            ActiveClip {
                clip_id: id,
                class,
                samples,
                total_frames: frames,
                pos: 0,
                fade: None,
                cancel_after_fade: false,
            },
        );
        self.clip_status.insert(id, ClipStatus::Active);
        Ok(PlayRequest {
            clip_id: id,
            stream: stream_ref,
            frames,
            duration_ms: frames * 1000 / CANONICAL_SAMPLE_RATE as u64,
            queued: false,
        })
    }

    /// Append stereo frames to an already-active clip on `stream`, or start a
    /// new clip when the stream is idle. Used for streamed response audio.
    pub fn append_or_play_samples(
        &mut self,
        stream: &str,
        class: Option<StreamClass>,
        samples: Vec<f32>,
        urgent: bool,
    ) -> Result<(PlayRequest, bool), AudioError> {
        if samples.is_empty() || samples.len() % 2 != 0 {
            return Err(AudioError::invalid(
                "clip must be non-empty stereo interleaved F32 frames",
            ));
        }
        let bare = stream
            .trim()
            .strip_prefix("stream:")
            .unwrap_or(stream.trim());
        if bare.is_empty()
            || bare.contains(':')
            || bare.chars().any(|c| c.is_whitespace() || c == '/')
        {
            return Err(AudioError::invalid(format!(
                "invalid stream name '{stream}' (use e.g. sfx.chime or tts.response)"
            )));
        }
        let stream_ref = format!("stream:{bare}");
        let frames = (samples.len() / 2) as u64;
        let cancelling = self
            .active
            .get(&stream_ref)
            .is_some_and(|clip| clip.cancel_after_fade || clip.fade.is_some());
        if cancelling {
            if let Some(clip) = self.active.remove(&stream_ref) {
                if clip.clip_id != 0 {
                    self.clip_status.insert(clip.clip_id, ClipStatus::Cancelled);
                }
            }
        } else if let Some(clip) = self.active.get_mut(&stream_ref) {
            if clip.clip_id == 0 {
                return Err(AudioError::invalid(
                    "cannot append to the content sink stream",
                ));
            }
            if let Some(requested) = class {
                let existing = self.graph.streams.get(&stream_ref).map(|n| n.class);
                if existing.is_some_and(|existing| existing != requested) {
                    return Err(AudioError::invalid(format!(
                        "stream {stream_ref} has a different class"
                    )));
                }
            }
            clip.samples.extend_from_slice(&samples);
            clip.total_frames += frames;
            return Ok((
                PlayRequest {
                    clip_id: clip.clip_id,
                    stream: stream_ref,
                    frames,
                    duration_ms: frames * 1000 / CANONICAL_SAMPLE_RATE as u64,
                    queued: false,
                },
                true,
            ));
        }
        let request = self.play_samples(bare, class, samples, urgent)?;
        Ok((request, false))
    }

    /// Whether `stream` currently has an active clip.
    pub fn stream_has_active_clip(&self, stream: &str) -> bool {
        let bare = stream
            .trim()
            .strip_prefix("stream:")
            .unwrap_or(stream.trim());
        self.active
            .get(&format!("stream:{bare}"))
            .is_some_and(|clip| !clip.cancel_after_fade && clip.fade.is_none())
    }

    /// Cancel the active blocking clip(s) for `stream` (or all blocking clips
    /// when `None`) and drop queued clips for the same stream. Returns the
    /// number of clips cancelled (active + queued).
    pub fn cancel_stream(&mut self, stream: Option<&str>) -> u32 {
        let target = stream.map(|raw| {
            let bare = raw.trim().strip_prefix("stream:").unwrap_or(raw.trim());
            format!("stream:{bare}")
        });
        let mut cancelled = 0u32;
        for (stream_ref, clip) in self.active.iter_mut() {
            if clip.clip_id == 0 || !clip.class.blocks_announcements() {
                continue;
            }
            let matches = target.as_deref().is_none_or(|target| target == stream_ref);
            if matches {
                if clip.fade.is_none() {
                    clip.fade = Some(LinearFade::new(PREEMPT_FADE_FRAMES));
                }
                clip.cancel_after_fade = true;
                cancelled += 1;
            }
        }
        let mut kept = VecDeque::with_capacity(self.queued.len());
        while let Some(qclip) = self.queued.pop_front() {
            let matches = target
                .as_deref()
                .is_none_or(|target| target == qclip.stream);
            if matches {
                self.clip_status.insert(qclip.id, ClipStatus::Cancelled);
                cancelled += 1;
            } else {
                kept.push_back(qclip);
            }
        }
        self.queued = kept;
        cancelled
    }

    fn preempt_blocking_clips(&mut self) {
        for clip in self.active.values_mut() {
            if clip.clip_id != 0 && clip.class.blocks_announcements() && clip.fade.is_none() {
                clip.fade = Some(LinearFade::new(PREEMPT_FADE_FRAMES));
                clip.cancel_after_fade = true;
            }
        }
    }

    pub fn clip_status(&self, clip_id: u64) -> Option<ClipStatus> {
        self.clip_status.get(&clip_id).copied()
    }

    pub fn clear_clip_status(&mut self, clip_id: u64) {
        self.clip_status.remove(&clip_id);
    }

    /// Remove any active blocking clip immediately (used by barge-in/tests).
    pub fn cancel_all_blocking(&mut self) {
        self.preempt_blocking_clips();
        // Keep queued behind them; they will start once blockers fade out.
    }

    // ----- taps / recording / monitor / content -------------------------------

    pub fn tap_record(
        &mut self,
        source_or_tap: &str,
        target_frames: usize,
    ) -> Result<(Vec<f32>, u16), AudioError> {
        let name = source_or_tap
            .strip_prefix("tap:")
            .unwrap_or(source_or_tap)
            .trim();
        if !self.taps.contains_key(name) {
            return Err(AudioError::not_found(format!(
                "no tap '{name}' (add one with `audio tap add ... --name {name}`)"
            )));
        }
        let hist = self.taps.get(name).expect("checked");
        let channels = hist.channels();
        let frames = target_frames.min(hist.retained_frames() as usize);
        let data = hist.last_frames(frames);
        let mut mono = Vec::with_capacity(frames);
        convert_channels(&data, channels, 1, &mut mono);
        Ok((mono, channels))
    }

    pub fn begin_record(&mut self, target_frames: usize) -> u64 {
        let id = self.next_record_id;
        self.next_record_id += 1;
        self.record_requests.push(RecordRequest {
            id,
            target_frames,
            samples: Vec::with_capacity(target_frames),
            done: false,
        });
        id
    }

    /// Take a completed record buffer (returns None until it is complete).
    pub fn take_record(&mut self, id: u64) -> Option<Vec<f32>> {
        let pos = self
            .record_requests
            .iter()
            .position(|r| r.id == id && r.done)?;
        let req = self.record_requests.remove(pos);
        Some(req.samples)
    }

    /// Finish an in-progress recording early and return captured samples.
    pub fn finish_record(&mut self, id: u64) -> Option<Vec<f32>> {
        let pos = self.record_requests.iter().position(|r| r.id == id)?;
        let mut req = self.record_requests.remove(pos);
        req.done = true;
        Some(req.samples)
    }

    pub fn cancel_record(&mut self, id: u64) {
        self.record_requests.retain(|r| r.id != id);
    }

    pub fn monitor_start(&mut self, source: &str) -> Result<MonitorStatus, AudioError> {
        let source_ref = self.resolve_source_ref(source)?;
        if self.monitor.active {
            return Err(AudioError::conflict(
                "monitor is already running (stop it first)",
            ));
        }
        self.monitor.reset(Some(source_ref));
        Ok(self.monitor.status())
    }

    pub fn monitor_stop(&mut self) -> Result<MonitorStatus, AudioError> {
        if !self.monitor.active {
            return Err(AudioError::conflict("monitor is not running"));
        }
        self.monitor.active = false;
        Ok(self.monitor.status())
    }

    pub fn monitor_status(&self) -> MonitorStatus {
        self.monitor.status()
    }

    /// Append stereo interleaved 48 kHz frames from the content sink.
    pub fn push_content_frames(&mut self, stereo_frames: &[f32]) -> usize {
        let frames = stereo_frames.len() / 2;
        if frames == 0 {
            return 0;
        }
        for &sample in &stereo_frames[..frames * 2] {
            self.content_buffer.push_back(sample);
        }
        self.content_frames_received += frames as u64;
        self.counters.content_frames_received += frames as u64;
        let max_samples = CONTENT_BUFFER_MAX_FRAMES * 2;
        while self.content_buffer.len() > max_samples {
            if self.content_buffer.pop_front().is_some() {
                self.content_dropped_frames += 1;
            }
        }
        frames
    }

    /// Feed captured mono 48 kHz samples (default source) into pre-roll,
    /// taps targeting `source:local.default`, active monitor, and records.
    pub fn feed_capture(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        self.pre_roll.push_interleaved(samples);
        for (tap_name, spec) in &self.graph.taps {
            if spec.target == "source:local.default" {
                if let Some(hist) = self.taps.get_mut(tap_name) {
                    hist.push_interleaved(samples);
                }
            }
        }
        self.counters.samples_captured += samples.len() as u64;
        self.capture_frames += samples.len() as u64;
        let (rms, peak) = measure_db(samples);
        self.capture_meter_rms_db = rms;
        self.capture_meter_peak_db = peak;

        if self.monitor.active {
            self.monitor.partial.extend_from_slice(samples);
            while self.monitor.partial.len() >= CONTROL_QUANTUM_FRAMES {
                let chunk: Vec<f32> = self
                    .monitor
                    .partial
                    .drain(..CONTROL_QUANTUM_FRAMES)
                    .collect();
                self.monitor.observe_quantum(&chunk);
            }
        }

        for req in self.record_requests.iter_mut() {
            if req.done {
                continue;
            }
            let need = req.target_frames.saturating_sub(req.samples.len());
            if need == 0 {
                req.done = true;
                continue;
            }
            let take = need.min(samples.len());
            req.samples.extend_from_slice(&samples[..take]);
            if req.samples.len() >= req.target_frames {
                req.done = true;
            }
        }
    }

    /// Drain captured samples from an SPSC capture ring into `scratch` and
    /// feed them to the engine. Returns frames drained.
    pub fn drain_capture_ring(&mut self, ring: &SpscRing, scratch: &mut Vec<f32>) -> usize {
        let mut total = 0;
        loop {
            scratch.clear();
            scratch.resize(4096, 0.0);
            let popped = ring.pop_slice(scratch);
            if popped == 0 {
                break;
            }
            self.feed_capture(&scratch[..popped]);
            total += popped;
            if popped < scratch.len() {
                break;
            }
        }
        total
    }

    /// Drain content-sink frames from an SPSC ring into the content buffer.
    pub fn drain_content_ring(&mut self, ring: &SpscRing, scratch: &mut Vec<f32>) -> usize {
        let mut total = 0;
        loop {
            scratch.clear();
            scratch.resize(4096, 0.0);
            let popped = ring.pop_slice(scratch);
            if popped == 0 {
                break;
            }
            let frames = popped / 2;
            self.push_content_frames(&scratch[..frames * 2]);
            total += frames;
            if popped < scratch.len() {
                break;
            }
        }
        total
    }

    // ----- rendering ----------------------------------------------------------

    /// Render one 10 ms quantum into `out` (stereo interleaved, 960 samples).
    pub fn render_quantum_into(&mut self, out: &mut [f32; QUANTUM_SAMPLES]) {
        out.fill(0.0);
        let q = Q;

        // Inject pending content-sink audio as the reserved content stream
        // for this quantum (synthetic clip_id 0). Wait for a small prebuffer
        // (4 quanta = 40 ms) before activating, then keep streaming until the
        // buffer drains, so PipeWire's 1024-frame chunks never cause periodic
        // zero-padded gaps.
        let buffered_frames = self.content_buffer.len() / 2;
        if !self.content_stream_active && buffered_frames >= CONTENT_PREBUFFER_FRAMES {
            self.content_stream_active = true;
        }
        if self.content_stream_active {
            if buffered_frames == 0 {
                self.content_stream_active = false;
            } else {
                let frames = buffered_frames.min(q);
                let samples_len = frames * 2;
                let mut samples = Vec::with_capacity(QUANTUM_SAMPLES);
                for _ in 0..samples_len {
                    if let Some(v) = self.content_buffer.pop_front() {
                        samples.push(v);
                    }
                }
                if samples.len() < QUANTUM_SAMPLES {
                    samples.resize(QUANTUM_SAMPLES, 0.0);
                }
                if self.content_buffer.len() < 2 {
                    self.content_stream_active = false;
                }
                self.active.insert(
                    CONTENT_SINK_STREAM.to_owned(),
                    ActiveClip {
                        clip_id: 0,
                        class: StreamClass::Content,
                        samples,
                        total_frames: q as u64,
                        pos: 0,
                        fade: None,
                        cancel_after_fade: false,
                    },
                );
            }
        }

        let AudioEngine {
            backend: _,
            content_sink_name: _,
            content_exported: _,
            devices: _,
            graph,
            frame,
            started_wall_ms: _,
            pre_roll_frames: _,
            bus_names,
            bus_index,
            bus_order,
            bus_buf,
            active,
            queued,
            clip_status,
            next_clip_id: _,
            node_envs,
            duckers,
            rule_amps,
            rule_active,
            rule_current_db,
            stream_buf,
            env_buf,
            taps,
            tap_channels: _,
            content_buffer: _,
            content_stream_active: _,
            content_frames_received: _,
            content_dropped_frames: _,
            playback_underruns: _,
            monitor: _,
            pre_roll: _,
            capture_meter_rms_db: _,
            capture_meter_peak_db: _,
            capture_frames: _,
            record_requests: _,
            next_record_id: _,
            counters,
        } = self;

        // Active classes (unmuted streams with an active clip).
        let mut class_active = [false; 4];
        for stream_ref in active.keys() {
            if let Some(node) = graph.streams.get(stream_ref) {
                if !node.gain.muted {
                    class_active[class_index(node.class)] = true;
                }
            }
        }
        let active_now = ActiveClasses {
            response: class_active[class_index(StreamClass::Response)],
            announcement: class_active[class_index(StreamClass::Announcement)],
        };

        // Update duck envelopes and precompute per-rule per-sample amplitudes.
        for (ri, rule) in graph.duck_rules.iter().enumerate() {
            let trigger = class_active[class_index(rule.when)];
            rule_active[ri] = trigger;
            let target_db = if trigger { rule.db } else { 0.0 };
            if let Some(ducker) = duckers.get_mut(&rule.id) {
                ducker.set_target(target_db);
                ducker.fill_amps(&mut rule_amps[ri]);
                rule_current_db[ri] = ducker.current_db();
            } else {
                rule_amps[ri].fill(1.0);
                rule_current_db[ri] = target_db;
            }
        }

        bus_buf[..bus_names.len() * QUANTUM_SAMPLES].fill(0.0);

        // Mix active streams into their linked buses.
        let mut finished: Vec<(String, u64, ClipStatus)> = Vec::new();
        for (stream_ref, clip) in active.iter_mut() {
            if !graph.streams.contains_key(stream_ref) {
                continue;
            }
            stream_buf.fill(0.0);
            for n in 0..q {
                let idx = clip.pos + n as u64;
                if idx < clip.total_frames {
                    let slot = (idx as usize) * 2;
                    if slot + 1 < clip.samples.len() {
                        stream_buf[2 * n] = clip.samples[slot];
                        stream_buf[2 * n + 1] = clip.samples[slot + 1];
                    }
                }
            }
            clip.pos += q as u64;

            let Some(env) = node_envs.get_mut(stream_ref) else {
                continue;
            };
            env.fill_amps(env_buf);
            for (ri, rule) in graph.duck_rules.iter().enumerate() {
                if rule.target == *stream_ref {
                    for n in 0..q {
                        env_buf[n] *= rule_amps[ri][n];
                    }
                }
            }
            if let Some(fade) = clip.fade.as_mut() {
                for n in 0..q {
                    let g = env_buf[n] * fade.next_amp();
                    stream_buf[2 * n] *= g;
                    stream_buf[2 * n + 1] *= g;
                }
            } else {
                for n in 0..q {
                    let g = env_buf[n];
                    stream_buf[2 * n] *= g;
                    stream_buf[2 * n + 1] *= g;
                }
            }

            // Stream taps see the post-gain, post-duck stream. Mono taps get
            // the downmix, stereo taps get the stereo stream.
            for (tap_name, spec) in &graph.taps {
                if spec.target == *stream_ref {
                    if let Some(hist) = taps.get_mut(tap_name) {
                        if hist.channels() == 1 {
                            let mut mono = [0.0_f32; Q];
                            let pairs = stream_buf[..QUANTUM_SAMPLES].as_chunks::<2>().0;
                            for (n, frame) in pairs.iter().enumerate() {
                                mono[n] = 0.5 * (frame[0] + frame[1]);
                            }
                            hist.push_interleaved(&mono);
                        } else {
                            hist.push_interleaved(&stream_buf[..QUANTUM_SAMPLES]);
                        }
                    }
                }
            }

            // Stream -> bus links.
            for (from, to) in &graph.links {
                if from == stream_ref {
                    if let Some(&bi) = bus_index.get(to) {
                        let base = bi * QUANTUM_SAMPLES;
                        for n in 0..QUANTUM_SAMPLES {
                            bus_buf[base + n] += stream_buf[n];
                        }
                    }
                }
            }

            let fade_done = clip.fade.as_ref().is_some_and(|f| f.done());
            if clip.cancel_after_fade && fade_done {
                finished.push((stream_ref.clone(), clip.clip_id, ClipStatus::Cancelled));
            } else if clip.pos >= clip.total_frames {
                finished.push((stream_ref.clone(), clip.clip_id, ClipStatus::Finished));
            }
        }
        for (stream_ref, clip_id, status) in finished {
            active.remove(&stream_ref);
            if clip_id != 0 {
                clip_status.insert(clip_id, status);
                if status == ClipStatus::Finished {
                    counters.clips_played += 1;
                }
            }
        }

        // Process buses in topological order: apply bus gain/mute and duck
        // rules, then send into downstream buses / the default sink.
        for &bi in bus_order.iter() {
            let bus_ref = &bus_names[bi];
            if let Some(env) = node_envs.get_mut(bus_ref) {
                env.fill_amps(env_buf);
            } else {
                env_buf.fill(1.0);
            }
            for (ri, rule) in graph.duck_rules.iter().enumerate() {
                if rule.target == *bus_ref {
                    for n in 0..q {
                        env_buf[n] *= rule_amps[ri][n];
                    }
                }
            }
            let base = bi * QUANTUM_SAMPLES;
            for n in 0..q {
                let g = env_buf[n];
                bus_buf[base + 2 * n] *= g;
                bus_buf[base + 2 * n + 1] *= g;
            }

            for (tap_name, spec) in &graph.taps {
                if spec.target == *bus_ref {
                    if let Some(hist) = taps.get_mut(tap_name) {
                        hist.push_interleaved(&bus_buf[base..base + QUANTUM_SAMPLES]);
                    }
                }
            }

            for (from, to) in &graph.links {
                if from != bus_ref {
                    continue;
                }
                if let Some(&to_bi) = bus_index.get(to) {
                    if to_bi != bi {
                        let to_base = to_bi * QUANTUM_SAMPLES;
                        for n in 0..QUANTUM_SAMPLES {
                            let v = bus_buf[base + n];
                            bus_buf[to_base + n] += v;
                        }
                    }
                } else if to == "sink:local.default" {
                    for n in 0..QUANTUM_SAMPLES {
                        out[n] += bus_buf[base + n];
                    }
                }
            }
        }

        // Start queued clips whose blockers are gone.
        let mut active_now = active_now;
        let mut guard = queued.len() + 1;
        while guard > 0 {
            guard -= 1;
            let Some(front) = queued.front() else {
                break;
            };
            let decision = decide(front.class, front.urgent, &active_now);
            if decision == Decision::Queue {
                break;
            }
            let Some(qclip) = queued.pop_front() else {
                break;
            };
            if decision == Decision::PreemptThenPlay {
                for clip in active.values_mut() {
                    if clip.clip_id != 0 && clip.class.blocks_announcements() && clip.fade.is_none()
                    {
                        clip.fade = Some(LinearFade::new(PREEMPT_FADE_FRAMES));
                        clip.cancel_after_fade = true;
                    }
                }
            }
            if active.contains_key(&qclip.stream) {
                clip_status.insert(qclip.id, ClipStatus::Cancelled);
                continue;
            }
            match qclip.class {
                StreamClass::Response => active_now.response = true,
                StreamClass::Announcement => active_now.announcement = true,
                _ => {}
            }
            active.insert(
                qclip.stream,
                ActiveClip {
                    clip_id: qclip.id,
                    class: qclip.class,
                    samples: qclip.samples,
                    total_frames: qclip.frames,
                    pos: 0,
                    fade: None,
                    cancel_after_fade: false,
                },
            );
            clip_status.insert(qclip.id, ClipStatus::Active);
        }

        *frame += q as u64;
        counters.quanta_rendered += 1;
        counters.frames_rendered += q as u64;
    }

    // ----- snapshots ----------------------------------------------------------

    pub fn duck_rule_infos(&self) -> Vec<DuckRuleInfo> {
        self.graph
            .duck_rules
            .iter()
            .enumerate()
            .map(|(ri, rule)| DuckRuleInfo {
                id: rule.id.clone(),
                when: rule.when,
                target: rule.target.clone(),
                db: rule.db,
                attack_ms: rule.attack_ms,
                release_ms: rule.release_ms,
                active: self.rule_active.get(ri).copied().unwrap_or(false),
                current_db: self.rule_current_db.get(ri).copied().unwrap_or(0.0),
            })
            .collect()
    }

    fn duck_rule_info_by_id(&self, id: &str) -> Option<DuckRuleInfo> {
        self.duck_rule_infos().into_iter().find(|r| r.id == id)
    }

    fn tap_infos(&self) -> Vec<TapInfo> {
        self.graph
            .taps
            .values()
            .map(|spec| TapInfo {
                name: spec.name.clone(),
                target: spec.target.clone(),
                ring_ms: spec.ring_ms,
                channels: self.tap_channels.get(&spec.name).copied().unwrap_or(2),
                retained_frames: self
                    .taps
                    .get(&spec.name)
                    .map(|h| h.retained_frames())
                    .unwrap_or(0),
            })
            .collect()
    }

    fn active_stream_refs(&self) -> BTreeSet<String> {
        self.active
            .keys()
            .filter(|name| *name != CONTENT_SINK_STREAM)
            .cloned()
            .collect()
    }

    fn queued_stream_refs(&self) -> BTreeSet<String> {
        self.queued.iter().map(|q| q.stream.clone()).collect()
    }

    pub fn content_status(&self) -> ContentStatusResult {
        let bus = "bus:content";
        let bus_state = self.graph.buses.get(bus).cloned().unwrap_or_default();
        let duck_rules = self.duck_rule_infos();
        let duck_db: f32 = self
            .graph
            .duck_rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.target == bus || rule.target == CONTENT_SINK_STREAM)
            .map(|(ri, _)| self.rule_current_db.get(ri).copied().unwrap_or(0.0))
            .sum();
        let active =
            !self.content_buffer.is_empty() || self.active.contains_key(CONTENT_SINK_STREAM);
        ContentStatusResult {
            sink_name: self.content_sink_name.clone(),
            exported: self.content_exported,
            bus: bus.to_owned(),
            stream: CONTENT_SINK_STREAM.to_owned(),
            active,
            frames_received: self.content_frames_received,
            queued_frames: (self.content_buffer.len() / 2) as u64,
            gain_db: bus_state.gain_db,
            muted: bus_state.muted,
            duck_db,
            duck_rules,
        }
    }

    pub fn graph_snapshot(&self) -> GraphSnapshot {
        let active = self.active_stream_refs();
        let queued = self.queued_stream_refs();
        GraphSnapshot {
            backend: self.backend.name.clone(),
            simulated: self.backend.simulated,
            content_sink: self.content_sink_name.clone(),
            content_exported: self.content_exported,
            sources: self.devices.sources.clone(),
            sinks: self.devices.sinks.clone(),
            buses: self.graph.bus_info(),
            streams: self.graph.stream_info(&active, &queued),
            links: self.graph.link_info(),
            taps: self.tap_infos(),
            duck_rules: self.duck_rule_infos(),
        }
    }

    pub fn devices_result(&self) -> DevicesResult {
        DevicesResult {
            backend: self.backend.name.clone(),
            simulated: self.backend.simulated,
            sources: self.devices.sources.clone(),
            sinks: self.devices.sinks.clone(),
            default_source: self.devices.default_source().to_owned(),
            default_sink: self.devices.default_sink().to_owned(),
            content_sink: self.content_sink_name.clone(),
            content_exported: self.content_exported,
        }
    }

    pub fn status_result(&self) -> AudioStatusResult {
        let snapshot = self.graph_snapshot();
        let timeline = TimelineInfo {
            frame: self.frame,
            sample_rate: CANONICAL_SAMPLE_RATE,
            ts_mono_ms: self.frame * 1000 / CANONICAL_SAMPLE_RATE as u64,
            started_wall_ms: self.started_wall_ms,
        };
        AudioStatusResult {
            backend: self.backend.name.clone(),
            simulated: self.backend.simulated,
            backend_detail: self.backend.detail.clone(),
            format: audio_format_info(),
            timeline,
            default_source: self.devices.default_source().to_owned(),
            default_sink: self.devices.default_sink().to_owned(),
            content_sink: snapshot.content_sink,
            content_exported: snapshot.content_exported,
            sources: snapshot.sources,
            sinks: snapshot.sinks,
            buses: snapshot.buses,
            streams: snapshot.streams,
            links: snapshot.links,
            taps: snapshot.taps,
            duck_rules: snapshot.duck_rules,
            monitor: self.monitor.status(),
            content: self.content_status(),
            counters: AudioCounters {
                playback_underruns: self.playback_underruns.load(Ordering::Relaxed),
                ..self.counters.clone()
            },
        }
    }

    pub fn capture_levels(&self) -> (f32, f32, u64) {
        (
            self.capture_meter_rms_db,
            self.capture_meter_peak_db,
            self.capture_frames,
        )
    }

    pub fn pre_roll_history(&self) -> &AudioHistory {
        &self.pre_roll
    }

    pub fn drop_queued(&mut self) {
        for q in self.queued.drain(..) {
            self.clip_status.insert(q.id, ClipStatus::Cancelled);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkResult2 {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Bus,
    Stream,
    Source,
    Sink,
    Other,
}

fn ref_kind(reference: &str) -> RefKind {
    if reference.starts_with("bus:") {
        RefKind::Bus
    } else if reference.starts_with("stream:") {
        RefKind::Stream
    } else if reference.starts_with("source:") {
        RefKind::Source
    } else if reference.starts_with("sink:") {
        RefKind::Sink
    } else {
        RefKind::Other
    }
}

fn validate_duck_values(db: f32, attack_ms: u32, release_ms: u32) -> Result<(), AudioError> {
    if !db.is_finite() || !(-80.0..=0.0).contains(&db) {
        return Err(AudioError::invalid(
            "duck db must be finite and within -80..=0 dB (attenuation only)",
        ));
    }
    if attack_ms > 60_000 || release_ms > 60_000 {
        return Err(AudioError::invalid(
            "duck attack_ms/release_ms must be <= 60000",
        ));
    }
    Ok(())
}

/// Read-only resolution helper used during initialization and mutations.
struct Probe<'a> {
    graph: &'a Graph,
    devices: &'a DeviceDirectory,
}

impl<'a> Probe<'a> {
    fn resolve_mix_target(&self, raw: &str) -> Result<String, AudioError> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(AudioError::invalid("target must not be empty"));
        }
        if let Some(rest) = s.strip_prefix("bus:") {
            let target = format!("bus:{rest}");
            if self.graph.buses.contains_key(&target) {
                return Ok(target);
            }
            return Err(AudioError::not_found(format!("unknown bus '{target}'")));
        }
        if let Some(rest) = s.strip_prefix("stream:") {
            let target = format!("stream:{rest}");
            if self.graph.streams.contains_key(&target) {
                return Ok(target);
            }
            return Err(AudioError::not_found(format!("unknown stream '{target}'")));
        }
        if s.starts_with("source:") || s.starts_with("sink:") || s.starts_with("tap:") {
            return Err(AudioError::invalid(format!(
                "target '{raw}' is not a bus or stream"
            )));
        }
        if self.graph.streams.contains_key(&format!("stream:{s}")) {
            return Ok(format!("stream:{s}"));
        }
        if self.graph.buses.contains_key(&format!("bus:{s}")) {
            return Ok(format!("bus:{s}"));
        }
        Err(AudioError::not_found(format!(
            "unknown bus or stream '{raw}' (try `media-hub audio graph`)"
        )))
    }

    fn resolve_link_endpoint(&self, raw: &str, is_to: bool) -> Result<String, AudioError> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(AudioError::invalid("link endpoint must not be empty"));
        }
        if let Some(rest) = s.strip_prefix("source:") {
            let dev = self
                .devices
                .find_source(rest)
                .ok_or_else(|| AudioError::not_found(format!("unknown source device '{rest}'")))?;
            return Ok(format!("source:{}", dev.id));
        }
        if let Some(rest) = s.strip_prefix("sink:") {
            let dev = self
                .devices
                .find_sink(rest)
                .ok_or_else(|| AudioError::not_found(format!("unknown sink device '{rest}'")))?;
            return Ok(format!("sink:{}", dev.id));
        }
        if let Some(rest) = s.strip_prefix("bus:") {
            let target = format!("bus:{rest}");
            if self.graph.buses.contains_key(&target) {
                return Ok(target);
            }
            return Err(AudioError::not_found(format!("unknown bus '{target}'")));
        }
        if let Some(rest) = s.strip_prefix("stream:") {
            let target = format!("stream:{rest}");
            if self.graph.streams.contains_key(&target) {
                return Ok(target);
            }
            return Err(AudioError::not_found(format!("unknown stream '{target}'")));
        }
        if s.starts_with("tap:") {
            return Err(AudioError::invalid(format!(
                "tap '{s}' is not a link endpoint"
            )));
        }
        // Bare references: prefer graph nodes matching the expected side.
        let stream_ref = format!("stream:{s}");
        let bus_ref = format!("bus:{s}");
        if is_to {
            if self.graph.buses.contains_key(&bus_ref) {
                return Ok(bus_ref);
            }
            if let Some(dev) = self.devices.find_sink(s) {
                return Ok(format!("sink:{}", dev.id));
            }
            if self.graph.streams.contains_key(&stream_ref) {
                return Ok(stream_ref);
            }
        } else {
            if self.graph.streams.contains_key(&stream_ref) {
                return Ok(stream_ref);
            }
            if self.graph.buses.contains_key(&bus_ref) {
                return Ok(bus_ref);
            }
            if let Some(dev) = self.devices.find_source(s) {
                return Ok(format!("source:{}", dev.id));
            }
            if let Some(dev) = self.devices.find_sink(s) {
                return Ok(format!("sink:{}", dev.id));
            }
        }
        Err(AudioError::not_found(format!(
            "unknown link endpoint '{raw}' (try `media-hub audio graph` or `audio devices`)"
        )))
    }
}

/// Load an audio file (WAV) into canonical stereo 48 kHz F32 frames for
/// playback. Resamples and converts channels at the edge.
pub fn load_clip_stereo_48k(path: &std::path::Path) -> Result<Vec<f32>, AudioError> {
    let wav = read_wav(path).map_err(|err| match err {
        WavError::Io(e) => AudioError::io(format!("cannot read {}: {e}", path.display())),
        other => AudioError::invalid(format!("{}: {other}", path.display())),
    })?;
    let resampled = crate::resample::resample_all(
        &wav.samples,
        wav.sample_rate,
        CANONICAL_SAMPLE_RATE,
        wav.channels,
    );
    let mut stereo = Vec::with_capacity(resampled.len() * 2);
    convert_channels(&resampled, wav.channels, 2, &mut stereo);
    Ok(stereo)
}
