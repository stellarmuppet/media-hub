//! Event envelope and event-log header.

use crate::ids::{Generation, SessionId, TraceId, TurnId};
use crate::EVENT_LOG_HEADER_TYPE;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Event kinds used by the M0 foundations. New kinds are additive.
pub const KIND_SYSTEM_STARTED: &str = "system.started";
pub const KIND_SYSTEM_STOPPING: &str = "system.stopping";
pub const KIND_SYSTEM_RELOAD: &str = "system.reload";
pub const KIND_SYSTEM_RELOAD_FAILED: &str = "system.reload_failed";
pub const KIND_SYSTEM_SHUTDOWN: &str = "system.shutdown";
pub const KIND_AUDIO_STARTED: &str = "audio.started";
pub const KIND_AUDIO_LINK: &str = "audio.link";
pub const KIND_AUDIO_UNLINK: &str = "audio.unlink";
pub const KIND_AUDIO_GAIN: &str = "audio.gain";
pub const KIND_AUDIO_MUTE: &str = "audio.mute";
pub const KIND_AUDIO_DUCK_ADD: &str = "audio.duck.add";
pub const KIND_AUDIO_DUCK_REMOVE: &str = "audio.duck.remove";
pub const KIND_AUDIO_TAP_ADD: &str = "audio.tap.add";
pub const KIND_AUDIO_TAP_REMOVE: &str = "audio.tap.remove";
pub const KIND_AUDIO_PLAY: &str = "audio.play";
pub const KIND_AUDIO_RECORD: &str = "audio.record";
pub const KIND_AUDIO_MONITOR_START: &str = "audio.monitor.start";
pub const KIND_AUDIO_MONITOR_STOP: &str = "audio.monitor.stop";
pub const KIND_AUDIO_PTT_START: &str = "audio.ptt.start";
pub const KIND_AUDIO_PTT_STOP: &str = "audio.ptt.stop";
pub const KIND_AUDIO_PTT_CANCEL: &str = "audio.ptt.cancel";
pub const KIND_AUDIO_APPEND: &str = "audio.append";
pub const KIND_AUDIO_APPEND_PCM: &str = "audio.append_pcm";
pub const KIND_AUDIO_CANCEL: &str = "audio.cancel";
pub const KIND_WEB_STARTED: &str = "web.started";
pub const KIND_WEB_STOPPED: &str = "web.stopped";
pub const KIND_WEB_SESSION_OPEN: &str = "web.session.open";
pub const KIND_WEB_SESSION_CLOSE: &str = "web.session.close";
pub const KIND_WEB_TURN: &str = "web.turn";
pub const KIND_WEB_TRANSCRIPT: &str = "web.transcript";
pub const KIND_WEB_RESPONSE: &str = "web.response";
pub const KIND_WEB_TIMING: &str = "web.turn.timing";
pub const KIND_WEB_OUTPUT_CANCEL: &str = "web.output.cancel";
pub const KIND_WEB_ERROR: &str = "web.error";
pub const KIND_WEB_PLAYBACK_DONE: &str = "web.playback.done";
pub const KIND_WEB_CONVERSATION_RESET: &str = "web.conversation.reset";
pub const KIND_ATTACHMENT_ADDED: &str = "attachment.added";

/// One typed event in the hub event log and on the `event` notification stream.
///
/// `ts_mono_ms` is milliseconds since hub start; `ts_wall` is Unix epoch
/// milliseconds. Unknown kinds are preserved by readers (additive schema).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub ts_mono_ms: u64,
    pub ts_wall: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<TurnId>,
    #[serde(default)]
    pub generation: Generation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<TraceId>,
    pub kind: String,
    #[serde(default)]
    pub payload: Value,
}

/// First line of a JSONL event log file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventLogHeader {
    #[serde(rename = "type")]
    pub record_type: String,
    pub schema_version: u32,
    pub created_by: String,
    pub created_wall: u64,
}

impl EventLogHeader {
    pub fn new(created_by: impl Into<String>, created_wall: u64, schema_version: u32) -> Self {
        Self {
            record_type: EVENT_LOG_HEADER_TYPE.to_owned(),
            schema_version,
            created_by: created_by.into(),
            created_wall,
        }
    }
}
