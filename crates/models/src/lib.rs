//! Model plane boundary (M0 stub; Loom HTTP clients, role registry, fake
//! server and fixtures land in M2).
//!
//! The hub talks to models only through Loom (`loom-serve` HTTP profiles, or
//! upstream realtime when it lands) behind these client traits. Roles are
//! `chat`, `decision`, `asr`, `tts`, `transcribe`, and optional `turn`,
//! `activity`, `wakeword`; config binds each role to a deployment.

/// Common marker boundary for model-facing clients. M2 replaces this with
/// concrete traits (`ChatClient`, `StreamingRecognizer`,
/// `StreamingSynthesizer`, `DecisionClient`).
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
