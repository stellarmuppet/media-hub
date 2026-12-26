//! Wire types for the `audio.*` RPC namespace (M1 audio plane, design §2.3).

use crate::ids::TraceId;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Semantic class of an audio stream (drives routing, ducking, arbitration).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamClass {
    /// TTS of the current turn.
    Response,
    /// Chimes / earcons.
    Sfx,
    /// Music or other content routed through the hub.
    Content,
    /// Agent notifications (queued behind policy).
    Announcement,
}

impl StreamClass {
    pub fn as_str(self) -> &'static str {
        match self {
            StreamClass::Response => "response",
            StreamClass::Sfx => "sfx",
            StreamClass::Content => "content",
            StreamClass::Announcement => "announcement",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "response" | "tts" => Some(StreamClass::Response),
            "sfx" => Some(StreamClass::Sfx),
            "content" => Some(StreamClass::Content),
            "announcement" | "announce" => Some(StreamClass::Announcement),
            _ => None,
        }
    }

    /// Bus a newly created stream of this class is auto-linked to.
    pub fn default_bus(self) -> &'static str {
        match self {
            StreamClass::Content => "bus:content",
            StreamClass::Response | StreamClass::Sfx | StreamClass::Announcement => {
                "bus:interaction"
            }
        }
    }

    /// Whether a stream of this class counts as a blocking announcement
    /// trigger for arbitration.
    pub fn blocks_announcements(self) -> bool {
        matches!(self, StreamClass::Response | StreamClass::Announcement)
    }
}

impl fmt::Display for StreamClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    Source,
    Sink,
}

/// One discovered audio endpoint (logical ref: `source:<id>` / `sink:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// Stable device id, e.g. `local.default` or `local.<node.name>`.
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: DeviceKind,
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormatInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: String,
    pub analysis_sample_rate: u32,
    pub quantum_frames: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineInfo {
    /// Media position in 48 kHz frames from engine start.
    pub frame: u64,
    pub sample_rate: u32,
    /// Milliseconds since engine start (`frame * 1000 / 48000`).
    pub ts_mono_ms: u64,
    pub started_wall_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BusInfo {
    pub name: String,
    pub gain_db: f32,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamInfo {
    pub name: String,
    pub class: StreamClass,
    pub channels: u16,
    pub gain_db: f32,
    pub muted: bool,
    /// `idle`, `active`, or `queued`.
    pub state: String,
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkInfo {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TapInfo {
    pub name: String,
    pub target: String,
    pub ring_ms: u32,
    pub channels: u16,
    pub retained_frames: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DuckRuleInfo {
    pub id: String,
    pub when: StreamClass,
    pub target: String,
    pub db: f32,
    pub attack_ms: u32,
    pub release_ms: u32,
    /// Whether the triggering class is currently active.
    pub active: bool,
    /// Current applied attenuation (dB, <= 0).
    pub current_db: f32,
}

/// Logical audio graph snapshot (`audio.graph`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphSnapshot {
    pub backend: String,
    pub simulated: bool,
    pub content_sink: String,
    pub content_exported: bool,
    pub sources: Vec<DeviceInfo>,
    pub sinks: Vec<DeviceInfo>,
    pub buses: Vec<BusInfo>,
    pub streams: Vec<StreamInfo>,
    pub links: Vec<LinkInfo>,
    pub taps: Vec<TapInfo>,
    pub duck_rules: Vec<DuckRuleInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeterSample {
    pub frame: u64,
    pub rms_db: f32,
    pub peak_db: f32,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorStatus {
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub frames: u64,
    pub quanta: u64,
    pub active_quanta: u64,
    pub rms_db: f32,
    pub peak_db: f32,
    pub peak_hold_db: f32,
    pub recent: Vec<MeterSample>,
}

impl MonitorStatus {
    pub fn idle() -> Self {
        Self {
            active: false,
            source: None,
            frames: 0,
            quanta: 0,
            active_quanta: 0,
            rms_db: -120.0,
            peak_db: -120.0,
            peak_hold_db: -120.0,
            recent: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContentStatusResult {
    pub sink_name: String,
    pub exported: bool,
    pub bus: String,
    pub stream: String,
    pub active: bool,
    pub frames_received: u64,
    pub queued_frames: u64,
    pub gain_db: f32,
    pub muted: bool,
    /// Sum of currently applied duck-rule offsets targeting content.
    pub duck_db: f32,
    pub duck_rules: Vec<DuckRuleInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCounters {
    pub quanta_rendered: u64,
    pub frames_rendered: u64,
    pub clips_played: u64,
    pub samples_captured: u64,
    pub content_frames_received: u64,
    /// Frames PipeWire playback had to silence-fill because the playback
    /// ring underran (simulated backend stays 0).
    #[serde(default)]
    pub playback_underruns: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioStatusResult {
    pub backend: String,
    pub simulated: bool,
    pub backend_detail: String,
    pub format: AudioFormatInfo,
    pub timeline: TimelineInfo,
    pub default_source: String,
    pub default_sink: String,
    pub content_sink: String,
    pub content_exported: bool,
    pub sources: Vec<DeviceInfo>,
    pub sinks: Vec<DeviceInfo>,
    pub buses: Vec<BusInfo>,
    pub streams: Vec<StreamInfo>,
    pub links: Vec<LinkInfo>,
    pub taps: Vec<TapInfo>,
    pub duck_rules: Vec<DuckRuleInfo>,
    pub monitor: MonitorStatus,
    pub content: ContentStatusResult,
    pub counters: AudioCounters,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DevicesResult {
    pub backend: String,
    pub simulated: bool,
    pub sources: Vec<DeviceInfo>,
    pub sinks: Vec<DeviceInfo>,
    pub default_source: String,
    pub default_sink: String,
    pub content_sink: String,
    pub content_exported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkParams {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetParams {
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GainParams {
    pub target: String,
    pub db: f32,
    /// When true, `db` is added to the current gain instead of replacing it.
    #[serde(default)]
    pub delta: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MuteParams {
    pub target: String,
    #[serde(default)]
    pub muted: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DuckAddParams {
    #[serde(default)]
    pub id: Option<String>,
    pub when: String,
    pub target: String,
    pub db: f32,
    #[serde(default)]
    pub attack_ms: Option<u32>,
    #[serde(default)]
    pub release_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DuckRemoveParams {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TapAddParams {
    pub target: String,
    pub name: String,
    #[serde(default)]
    pub ring_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TapRemoveParams {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordParams {
    pub source: String,
    pub seconds: f64,
    pub out: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayParams {
    pub file: String,
    #[serde(default)]
    pub stream: Option<String>,
    #[serde(default)]
    pub class: Option<String>,
    #[serde(default)]
    pub urgent: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitorStartParams {
    #[serde(default)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PttStartParams {
    /// Maximum PTT recording length in seconds (default 30, max 120).
    pub max_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PttStopParams {
    pub id: u64,
    pub out: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PttCancelParams {
    pub id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppendParams {
    pub file: String,
    #[serde(default)]
    pub stream: Option<String>,
    #[serde(default)]
    pub class: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppendPcmParams {
    /// Path to a file containing raw little-endian PCM16 samples (no header).
    pub file: String,
    #[serde(default)]
    pub stream: Option<String>,
    #[serde(default)]
    pub class: Option<String>,
    /// Input sample rate (default 24000).
    #[serde(default)]
    pub sample_rate: Option<u32>,
    /// Input channel count (default 1).
    #[serde(default)]
    pub channels: Option<u16>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CancelParams {
    /// Stream to cancel (e.g. `tts.response`); omit to cancel all blocking
    /// clips.
    pub stream: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkResult {
    pub trace_id: TraceId,
    pub from: String,
    pub to: String,
    pub linked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlinkResult {
    pub trace_id: TraceId,
    pub from: String,
    pub to: String,
    pub unlinked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GainResult {
    pub trace_id: TraceId,
    pub target: String,
    pub gain_db: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuteResult {
    pub trace_id: TraceId,
    pub target: String,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DuckListResult {
    pub rules: Vec<DuckRuleInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DuckAddResult {
    pub trace_id: TraceId,
    pub rule: DuckRuleInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuckRemoveResult {
    pub trace_id: TraceId,
    pub removed: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TapAddResult {
    pub trace_id: TraceId,
    pub tap: TapInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TapRemoveResult {
    pub trace_id: TraceId,
    pub removed: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordResult {
    pub trace_id: TraceId,
    pub source: String,
    pub out: String,
    pub seconds: f64,
    pub frames: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub peak_db: f32,
    pub rms_db: f32,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayResult {
    pub trace_id: TraceId,
    pub stream: String,
    pub file: String,
    pub frames: u64,
    pub duration_ms: u64,
    pub queued: bool,
    pub waited: bool,
    /// `finished` or `cancelled` (e.g. preempted by an urgent announcement).
    pub outcome: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PttStartResult {
    pub id: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PttStopResult {
    pub trace_id: TraceId,
    pub id: u64,
    pub out: String,
    pub frames: u64,
    pub seconds: f64,
    pub sample_rate: u32,
    pub channels: u16,
    pub peak_db: f32,
    pub rms_db: f32,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PttCancelResult {
    pub trace_id: TraceId,
    pub id: u64,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendResult {
    pub trace_id: TraceId,
    pub stream: String,
    pub file: String,
    pub frames: u64,
    pub duration_ms: u64,
    /// `true` when appended to an already-active stream clip, `false` when a
    /// new clip was started.
    pub appended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelResult {
    pub trace_id: TraceId,
    pub cancelled: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorStartResult {
    pub trace_id: TraceId,
    pub monitor: MonitorStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorStopResult {
    pub trace_id: TraceId,
    pub monitor: MonitorStatus,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_class_roundtrip() {
        for class in [
            StreamClass::Response,
            StreamClass::Sfx,
            StreamClass::Content,
            StreamClass::Announcement,
        ] {
            assert_eq!(StreamClass::parse(class.as_str()), Some(class));
            let json = serde_json::to_string(&class).unwrap();
            assert_eq!(json, format!("\"{}\"", class.as_str()));
            let back: StreamClass = serde_json::from_str(&json).unwrap();
            assert_eq!(back, class);
        }
        assert_eq!(StreamClass::parse("bogus"), None);
    }

    #[test]
    fn graph_snapshot_json_shape_is_stable() {
        let snapshot = GraphSnapshot {
            backend: "simulated".into(),
            simulated: true,
            content_sink: "media_hub.content".into(),
            content_exported: false,
            sources: Vec::new(),
            sinks: Vec::new(),
            buses: vec![BusInfo {
                name: "bus:interaction".into(),
                gain_db: 0.0,
                muted: false,
            }],
            streams: Vec::new(),
            links: vec![LinkInfo {
                from: "bus:interaction".into(),
                to: "bus:master".into(),
            }],
            taps: Vec::new(),
            duck_rules: vec![DuckRuleInfo {
                id: "duck.response-content".into(),
                when: StreamClass::Response,
                target: "bus:content".into(),
                db: -12.0,
                attack_ms: 150,
                release_ms: 400,
                active: false,
                current_db: 0.0,
            }],
        };
        let value = serde_json::to_value(&snapshot).unwrap();
        for key in [
            "backend",
            "simulated",
            "content_sink",
            "content_exported",
            "sources",
            "sinks",
            "buses",
            "streams",
            "links",
            "taps",
            "duck_rules",
        ] {
            assert!(value.get(key).is_some(), "missing key {key}");
        }
        assert_eq!(value["buses"][0]["name"], "bus:interaction");
        assert_eq!(value["duck_rules"][0]["when"], "response");
        assert_eq!(value["duck_rules"][0]["target"], "bus:content");
    }
}
