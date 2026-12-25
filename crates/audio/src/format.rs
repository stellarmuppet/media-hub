//! Sample formats and conversions at the audio-plane edges.
//!
//! Canonical internal audio is 48 kHz F32; voice streams are mono, content
//! and device output are stereo. Conversions clamp and round deterministically.

use serde::{Deserialize, Serialize};

/// Canonical internal sample rate.
pub const CANONICAL_SAMPLE_RATE: u32 = 48_000;
/// Analysis / ASR view sample rate.
pub const ANALYSIS_SAMPLE_RATE: u32 = 16_000;
/// 10 ms control/analysis quantum at 48 kHz.
pub const CONTROL_QUANTUM_FRAMES: usize = 480;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
}

impl AudioFormat {
    pub const CANONICAL: Self = Self {
        sample_rate: CANONICAL_SAMPLE_RATE,
        channels: 1,
    };

    pub const CANONICAL_STEREO: Self = Self {
        sample_rate: CANONICAL_SAMPLE_RATE,
        channels: 2,
    };

    pub fn frames_per_ms(&self) -> f64 {
        self.sample_rate as f64 / 1000.0
    }
}

/// Convert an F32 sample in `[-1, 1]` to signed 16-bit PCM (rounded).
pub fn f32_to_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    let scaled = (sample * 32768.0).round();
    scaled.clamp(i16::MIN as f32, i16::MAX as f32) as i16
}

/// Convert signed 16-bit PCM to F32.
pub fn i16_to_f32(sample: i16) -> f32 {
    sample as f32 / 32768.0
}

/// Convert interleaved frames to another channel count.
///
/// Supported: 1 -> 1/2 (duplicate), 2 -> 1 (average) / 2 (copy). Other
/// combinations are left to the caller (the mixer supports mono/stereo).
pub fn convert_channels(input: &[f32], from: u16, to: u16, out: &mut Vec<f32>) {
    let out_start = out.len();
    match (from, to) {
        (1, 1) | (2, 2) => out.extend_from_slice(input),
        (1, 2) => {
            out.reserve(input.len() * 2);
            for &s in input {
                out.push(s);
                out.push(s);
            }
        }
        (2, 1) => {
            out.reserve(input.len() / 2);
            for pair in input.as_chunks::<2>().0 {
                out.push(0.5 * (pair[0] + pair[1]));
            }
        }
        _ => {
            // Generic fallback: pick/average channels without failing.
            let from = from.max(1) as usize;
            let to = to.max(1) as usize;
            for frame in input.chunks_exact(from) {
                for ch in 0..to {
                    out.push(if ch < from {
                        frame[ch]
                    } else {
                        frame[from - 1]
                    });
                }
            }
        }
    }
    debug_assert!(out.len() >= out_start);
}

/// Downmix interleaved frames to mono (averaging channels).
pub fn to_mono(input: &[f32], channels: u16, out: &mut Vec<f32>) {
    match channels {
        1 => out.extend_from_slice(input),
        2 => out.reserve(input.len() / 2),
        _ => {}
    }
    if channels > 1 {
        let ch = channels as usize;
        for frame in input.chunks_exact(ch) {
            let sum: f32 = frame.iter().sum();
            out.push(sum / ch as f32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm16_roundtrip_and_clamping() {
        for value in [0.0, 0.5, -0.5, 0.999, -0.999] {
            let pcm = f32_to_i16(value);
            let back = i16_to_f32(pcm);
            assert!((back - value).abs() < 1.0 / 32768.0, "{value} -> {back}");
        }
        assert_eq!(f32_to_i16(2.0), i16::MAX);
        assert_eq!(f32_to_i16(-2.0), i16::MIN);
        assert_eq!(f32_to_i16(f32::NAN), 0);
    }

    #[test]
    fn channel_conversions() {
        let mut out = Vec::new();
        convert_channels(&[0.25, 0.5], 1, 2, &mut out);
        assert_eq!(out, vec![0.25, 0.25, 0.5, 0.5]);
        let mut mono = Vec::new();
        convert_channels(&out, 2, 1, &mut mono);
        assert_eq!(mono, vec![0.25, 0.5]);

        let mut mono = Vec::new();
        to_mono(&[1.0, 0.0, 0.5, 0.5], 2, &mut mono);
        assert_eq!(mono, vec![0.5, 0.5]);
    }

    #[test]
    fn canonical_constants() {
        assert_eq!(AudioFormat::CANONICAL.sample_rate, 48_000);
        assert_eq!(AudioFormat::CANONICAL_STEREO.channels, 2);
        assert_eq!(CONTROL_QUANTUM_FRAMES, 480);
        assert_eq!(ANALYSIS_SAMPLE_RATE, 16_000);
        assert_eq!(AudioFormat::CANONICAL.frames_per_ms(), 48.0);
    }
}
