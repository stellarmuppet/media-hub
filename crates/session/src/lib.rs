//! Session/turn controller boundary (M0 stub; turn loop lands in M3,
//! decision models and conversation windows in M4).

/// Session states per design §2.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// No active dialogue; only local DSP and wake/VAD run.
    Idle,
    /// Capturing an utterance (pre-roll + utterance buffer).
    Listening,
    /// Candidate end of utterance; deciding commit/extend/timeout.
    Deliberating,
    /// Reply streaming/playing; listening for barge-in.
    Responding,
}

/// Activation shape that opened the current session/turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activation {
    PushToTalk,
    WakeWord,
    InjectedText,
}
