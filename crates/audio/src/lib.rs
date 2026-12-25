//! Audio plane boundary (M0 stub; full graph/mixer/DSP lands in M1).
//!
//! Canonical internal audio is 48 kHz F32; analysis/ASR uses a 16 kHz view.
//! Real-time callbacks will run on dedicated threads with preallocated
//! buffers and lock-free rings; M0 only fixes the boundary trait and the
//! simulated backend used by offline tests.

pub const CANONICAL_SAMPLE_RATE: u32 = 48_000;
pub const ANALYSIS_SAMPLE_RATE: u32 = 16_000;
/// 10 ms control/analysis quantum at 48 kHz.
pub const CONTROL_QUANTUM_FRAMES: usize = 480;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl AudioFormat {
    pub const CANONICAL: Self = Self {
        sample_rate: CANONICAL_SAMPLE_RATE,
        channels: 1,
    };
}

/// Audio device backend boundary. `audio-pipewire` (M1) implements this for
/// real devices; [`SimulatedBackend`] is the deterministic test backend.
pub trait Backend: Send {
    fn name(&self) -> &'static str;
    fn is_simulated(&self) -> bool {
        false
    }
    fn canonical_format(&self) -> AudioFormat {
        AudioFormat::CANONICAL
    }
}

/// Deterministic, device-free backend for tests and replay.
#[derive(Debug, Clone, Copy, Default)]
pub struct SimulatedBackend;

impl Backend for SimulatedBackend {
    fn name(&self) -> &'static str {
        "simulated"
    }

    fn is_simulated(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_backend_is_ready() {
        let backend = SimulatedBackend;
        assert_eq!(backend.name(), "simulated");
        assert!(backend.is_simulated());
        assert_eq!(backend.canonical_format(), AudioFormat::CANONICAL);
        assert_eq!(CONTROL_QUANTUM_FRAMES, 480);
    }
}
