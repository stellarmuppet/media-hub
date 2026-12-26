//! JSON-RPC 2.0 envelopes and stable error codes for `mh.rpc.v1`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

pub const JSONRPC_VERSION: &str = "2.0";

/// JSON-RPC request/response id.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcId {
    Number(i64),
    String(String),
    Null,
}

impl fmt::Display for RpcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RpcId::Number(n) => write!(f, "{n}"),
            RpcId::String(s) => write!(f, "{s:?}"),
            RpcId::Null => f.write_str("null"),
        }
    }
}

/// One JSON-RPC request object (one per newline-delimited line).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: RpcId,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl RpcRequest {
    pub fn new(id: RpcId, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id,
            method: method.into(),
            params,
        }
    }
}

/// Server-to-client notification (e.g. `event` for `events.subscribe`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcSuccess {
    pub jsonrpc: String,
    pub id: RpcId,
    pub result: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcFailure {
    pub jsonrpc: String,
    pub id: RpcId,
    pub error: RpcError,
}

/// Either a success or a failure response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcResponse {
    Success(RpcSuccess),
    Failure(RpcFailure),
}

/// Stable error categories. The numeric `error.code` is the JSON-RPC class;
/// the string code lives in `error.data.code` and is the stable API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    ParseError,
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    Internal,
    Usage,
    NotFound,
    Conflict,
    BackendUnavailable,
}

impl ErrorCode {
    pub fn numeric(self) -> i32 {
        match self {
            ErrorCode::ParseError => -32700,
            ErrorCode::InvalidRequest => -32600,
            ErrorCode::MethodNotFound => -32601,
            ErrorCode::InvalidParams => -32602,
            ErrorCode::Internal => -32603,
            ErrorCode::Usage => -32000,
            ErrorCode::NotFound => -32001,
            ErrorCode::Conflict => -32002,
            ErrorCode::BackendUnavailable => -32003,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::ParseError => "parse_error",
            ErrorCode::InvalidRequest => "invalid_request",
            ErrorCode::MethodNotFound => "method_not_found",
            ErrorCode::InvalidParams => "invalid_params",
            ErrorCode::Internal => "internal",
            ErrorCode::Usage => "usage",
            ErrorCode::NotFound => "not_found",
            ErrorCode::Conflict => "conflict",
            ErrorCode::BackendUnavailable => "backend_unavailable",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "parse_error" => ErrorCode::ParseError,
            "invalid_request" => ErrorCode::InvalidRequest,
            "method_not_found" => ErrorCode::MethodNotFound,
            "invalid_params" => ErrorCode::InvalidParams,
            "internal" => ErrorCode::Internal,
            "usage" => ErrorCode::Usage,
            "not_found" => ErrorCode::NotFound,
            "conflict" => ErrorCode::Conflict,
            "backend_unavailable" => ErrorCode::BackendUnavailable,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcErrorData {
    /// Stable string error code (`ErrorCode::as_str`).
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<RpcErrorData>,
}

impl RpcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: code.numeric(),
            message: message.into(),
            data: Some(RpcErrorData {
                code: code.as_str().to_owned(),
                hint: None,
                details: None,
            }),
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        if let Some(data) = self.data.as_mut() {
            data.hint = Some(hint.into());
        }
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        if let Some(data) = self.data.as_mut() {
            data.details = Some(details);
        }
        self
    }

    /// Stable string code, if the error carries one.
    pub fn error_code(&self) -> Option<ErrorCode> {
        self.data
            .as_ref()
            .and_then(|data| ErrorCode::from_code(&data.code))
    }

    pub fn hint(&self) -> Option<&str> {
        self.data.as_ref().and_then(|data| data.hint.as_deref())
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let code = self
            .data
            .as_ref()
            .map(|data| data.code.as_str())
            .unwrap_or("error");
        write!(f, "{code} ({}): {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

/// Method name constants.
pub mod methods {
    pub const SYSTEM_VERSION: &str = "system.version";
    pub const SYSTEM_DESCRIBE: &str = "system.describe";
    pub const SYSTEM_STATUS: &str = "system.status";
    pub const SYSTEM_DOCTOR: &str = "system.doctor";
    pub const SYSTEM_METRICS: &str = "system.metrics";
    pub const SYSTEM_CONFIG_GET: &str = "system.config.get";
    pub const SYSTEM_RELOAD: &str = "system.reload";
    pub const SYSTEM_SHUTDOWN: &str = "system.shutdown";
    pub const EVENTS_SUBSCRIBE: &str = "events.subscribe";
    pub const EVENTS_UNSUBSCRIBE: &str = "events.unsubscribe";
    pub const EVENTS_RECENT: &str = "events.recent";
    pub const TRACE_GET: &str = "trace.get";
    pub const TRACE_LAST: &str = "trace.last";
    pub const TRACE_FOLLOW: &str = "trace.follow";
    pub const AUDIO_STATUS: &str = "audio.status";
    pub const AUDIO_DEVICES: &str = "audio.devices";
    pub const AUDIO_GRAPH: &str = "audio.graph";
    pub const AUDIO_LINK: &str = "audio.link";
    pub const AUDIO_UNLINK: &str = "audio.unlink";
    pub const AUDIO_GAIN: &str = "audio.gain";
    pub const AUDIO_MUTE: &str = "audio.mute";
    pub const AUDIO_DUCK_LIST: &str = "audio.duck.list";
    pub const AUDIO_DUCK_ADD: &str = "audio.duck.add";
    pub const AUDIO_DUCK_REMOVE: &str = "audio.duck.remove";
    pub const AUDIO_TAP_ADD: &str = "audio.tap.add";
    pub const AUDIO_TAP_REMOVE: &str = "audio.tap.remove";
    pub const AUDIO_RECORD: &str = "audio.record";
    pub const AUDIO_PLAY: &str = "audio.play";
    pub const AUDIO_MONITOR_START: &str = "audio.monitor.start";
    pub const AUDIO_MONITOR_STOP: &str = "audio.monitor.stop";
    pub const AUDIO_CONTENT_STATUS: &str = "audio.content.status";
    pub const AUDIO_PTT_START: &str = "audio.ptt.start";
    pub const AUDIO_PTT_STOP: &str = "audio.ptt.stop";
    pub const AUDIO_PTT_CANCEL: &str = "audio.ptt.cancel";
    pub const AUDIO_APPEND: &str = "audio.append";
    pub const AUDIO_APPEND_PCM: &str = "audio.append_pcm";
    pub const AUDIO_CANCEL: &str = "audio.cancel";
    pub const MODELS_ROLES: &str = "models.roles";
    pub const MODELS_CATALOG: &str = "models.catalog";
    pub const MODELS_HEALTH: &str = "models.health";
    pub const MODELS_VOICES_LIST: &str = "models.voices.list";
    pub const MODELS_VOICES_REGISTER: &str = "models.voices.register";
}
