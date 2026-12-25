//! Audio plane: pure DSP, logical graph, mixer/envelopes/arbitration/ducking,
//! timeline, taps, simulated backend, and the deterministic engine used by
//! the hub (and by offline tests without PipeWire).
//!
//! Canonical internal audio is 48 kHz F32; voice streams are mono, content
//! and device output are stereo. Resampling happens at the edges (input
//! files, 16 kHz analysis view, 24 kHz TTS output, devices).

pub mod arbitration;
pub mod backend;
pub mod engine;
pub mod envelope;
pub mod error;
pub mod format;
pub mod graph;
pub mod resample;
pub mod ring;
pub mod signal_gen;
pub mod wav;

pub use backend::{Backend, BackendInfo, DeviceDirectory, SimulatedBackend};
pub use engine::{
    load_clip_stereo_48k, AudioEngine, AudioEngineConfig, ClipStatus, DuckRuleConfig, PlayRequest,
    QUANTUM_SAMPLES,
};
pub use error::AudioError;
pub use format::{
    AudioFormat, ANALYSIS_SAMPLE_RATE, CANONICAL_SAMPLE_RATE, CONTROL_QUANTUM_FRAMES,
};
pub use media_hub_protocol::audio::*;
