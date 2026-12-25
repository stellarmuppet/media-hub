//! Deterministic test/simulated signal generation.

use std::f64::consts::TAU;

use crate::format::CANONICAL_SAMPLE_RATE;

/// Peak amplitude of the simulated microphone/record source (~-18 dBFS).
pub const SIMULATED_SOURCE_AMPLITUDE: f32 = 0.125;
/// Frequency of the simulated microphone/record source.
pub const SIMULATED_SOURCE_HZ: f64 = 440.0;

/// Generate a sine tone as interleaved F32.
pub fn sine_tone(
    freq_hz: f64,
    sample_rate: u32,
    frames: usize,
    channels: u16,
    amplitude: f32,
) -> Vec<f32> {
    let channels = channels.max(1) as usize;
    let mut out = Vec::with_capacity(frames * channels);
    for i in 0..frames {
        let value = (TAU * freq_hz * i as f64 / sample_rate as f64).sin() as f32 * amplitude;
        for _ in 0..channels {
            out.push(value);
        }
    }
    out
}

/// Deterministic simulated capture sample at absolute 48 kHz frame index.
pub fn simulated_source_sample(frame: u64) -> f32 {
    let phase = TAU * SIMULATED_SOURCE_HZ * frame as f64 / CANONICAL_SAMPLE_RATE as f64;
    (phase.sin() as f32) * SIMULATED_SOURCE_AMPLITUDE
}

/// Generate `frames` of the simulated mono 48 kHz capture source starting at
/// absolute frame `start_frame`.
pub fn simulated_source_frames(start_frame: u64, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|i| simulated_source_sample(start_frame + i as u64))
        .collect()
}

/// Measured RMS and peak of mono samples in dBFS.
pub fn measure_db(samples: &[f32]) -> (f32, f32) {
    if samples.is_empty() {
        return (-120.0, -120.0);
    }
    let mut sum_sq = 0.0_f64;
    let mut peak = 0.0_f32;
    for &s in samples {
        let s = if s.is_finite() { s } else { 0.0 };
        sum_sq += (s as f64) * (s as f64);
        peak = peak.max(s.abs());
    }
    let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
    (
        crate::envelope::amp_to_db(rms),
        crate::envelope::amp_to_db(peak),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_source_is_deterministic_and_continuous_across_chunks() {
        let all = simulated_source_frames(0, 1000);
        let a = simulated_source_frames(0, 480);
        let b = simulated_source_frames(480, 520);
        assert_eq!(&all[..480], &a[..]);
        assert_eq!(&all[480..], &b[..]);
        let (rms, peak) = measure_db(&all);
        assert!((peak - amp_to_db_const(0.125)).abs() < 0.1, "peak {peak}");
        // Sine RMS = peak - 3.01 dB.
        assert!((peak - rms - 3.01).abs() < 0.1, "rms {rms} peak {peak}");
    }

    fn amp_to_db_const(amp: f32) -> f32 {
        20.0 * amp.log10()
    }

    #[test]
    fn sine_tone_has_expected_peak() {
        let tone = sine_tone(1000.0, 48_000, 4800, 2, 0.25);
        assert_eq!(tone.len(), 9600);
        let mono: Vec<f32> = tone.iter().step_by(2).copied().collect();
        let (_, peak) = measure_db(&mono);
        assert!((peak - amp_to_db_const(0.25)).abs() < 0.05, "peak {peak}");
    }
}
