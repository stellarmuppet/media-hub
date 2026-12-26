//! Model plane boundary (M2): Loom HTTP clients, role registry, OpenCode
//! session adapter (voice POC), and speech phrase/gate helpers.
//!
//! The hub talks to models only through Loom (`loom-serve` HTTP profiles, or
//! upstream realtime when it lands) or an adapter behind these client traits.
//! Roles are `chat`, `decision`, `asr`, `tts`, `transcribe`, and optional
//! `turn`, `activity`, `wakeword`; config binds each role to a deployment.

pub mod http;
pub mod loom;
pub mod opencode;
pub mod roles;
pub mod speech;

pub use loom::{
    ChatMessage, ChatRequest, ChatResult, LoomClient, LoomError, LoomHealth, LoomModelInfo,
    SpeechRequest, SpeechStreamResult, Transcription,
};
pub use opencode::{OpenCodeChat, OpenCodeConfig, OpenCodeError, OpenCodeReply};
pub use roles::{ResolvedRole, RoleBinding, RoleError, RoleRegistry};
pub use speech::{gate_reply, sanitize_speakable, split_phrases, GateDecision};

/// Common marker boundary for model-facing clients.
pub trait ModelClient: Send + Sync {
    /// Logical role this client fills (e.g. `"asr"`).
    fn role(&self) -> &'static str;
}

/// Configured model roles recognized by the hub.
pub const ROLES: &[&str] = &[
    "chat",
    "decision",
    "asr",
    "tts",
    "transcribe",
    "turn",
    "activity",
    "wakeword",
];
