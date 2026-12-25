//! Signal layer boundary (M0 stub; deterministic analyzers and model-backed
//! observation producers land in M3/M4).
//!
//! Observation producers emit time-aligned probabilities on the hub media
//! timeline (speech activity, turn-yield/EOU, address/wake, barge-in type,
//! audio events). Loom recognition `activity` events are one producer; local
//! DSP analyzers are another.

/// A streaming signal analyzer (denoise, VAD, wake word, turn-taking helper).
pub trait Analyzer: Send {
    fn name(&self) -> &'static str;
}

/// Time-aligned signal observation (shape locked in M4).
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub producer: String,
    pub metric: String,
    pub start_frame: u64,
    pub end_frame: u64,
    pub value: f64,
}
