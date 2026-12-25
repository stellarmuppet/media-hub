//! Self-contained streaming resampler (windowed-sinc, Hann window).
//!
//! Justified equivalent to `rubato` for v0: resampling only happens at the
//! edges (16 kHz analysis view, 24 kHz TTS output, input files, devices) and
//! the ratios are fixed and rational (48k/16k/24k, 44.1k files). A 32-tap
//! Hann-windowed sinc with exact fractional phase and per-output weight
//! normalization is deterministic, dependency-free, and simple to test;
//! latency is small (`half` input frames). If measured quality ever needs
//! more, swap this module for `rubato` behind the same API.

use std::f64::consts::PI;

const TAPS: usize = 32;
const HALF: usize = TAPS / 2;

/// Streaming resampler for interleaved F32 audio.
#[derive(Debug, Clone)]
pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    channels: u16,
    /// Buffered interleaved input frames starting at absolute frame `buf_start`.
    buf: Vec<f32>,
    buf_start: u64,
    /// Total input frames fed so far.
    input_frames: u64,
    /// Next output frame index.
    output_frames: u64,
    finished: bool,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: u16) -> Self {
        Self {
            in_rate: in_rate.max(1),
            out_rate: out_rate.max(1),
            channels: channels.max(1),
            buf: Vec::new(),
            buf_start: 0,
            input_frames: 0,
            output_frames: 0,
            finished: false,
        }
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Feed interleaved input; appends ready interleaved output to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels as usize;
        let frames = input.len() / ch;
        self.input_frames += frames as u64;
        if self.in_rate == self.out_rate {
            out.extend_from_slice(&input[..frames * ch]);
            self.output_frames += frames as u64;
            return;
        }
        self.buf.extend_from_slice(&input[..frames * ch]);
        loop {
            let t = self.position(self.output_frames);
            let center = t.floor() as i64;
            if center + HALF as i64 >= self.input_frames as i64 {
                break;
            }
            self.emit(t, out);
            self.output_frames += 1;
        }
        self.trim();
    }

    /// Emit the remaining tail (up to `round(input_frames * out/in)` output
    /// frames) by treating missing future input as silence.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.in_rate == self.out_rate {
            return;
        }
        let expected = self.expected_output_frames();
        while self.output_frames < expected {
            let t = self.position(self.output_frames);
            self.emit(t, out);
            self.output_frames += 1;
        }
        self.trim();
        self.buf.clear();
        self.buf_start = self.input_frames;
    }

    fn expected_output_frames(&self) -> u64 {
        (self.input_frames as f64 * self.out_rate as f64 / self.in_rate as f64).round() as u64
    }

    fn position(&self, output_frame: u64) -> f64 {
        output_frame as f64 * self.in_rate as f64 / self.out_rate as f64
    }

    fn emit(&self, t: f64, out: &mut Vec<f32>) {
        let ch = self.channels as usize;
        let in_rate = self.in_rate as f64;
        let out_rate = self.out_rate as f64;
        // Kernel cutoff relative to input Nyquist: keep the full input band
        // when upsampling, band-limit for downsampling.
        let cutoff = 1.0_f64.min(out_rate / in_rate);
        let center = t.floor() as i64;
        for c in 0..ch {
            let mut acc = 0.0_f64;
            let mut weight_sum = 0.0_f64;
            for k in (-(HALF as i64) + 1)..=(HALF as i64) {
                let idx = center + k;
                let x = t - idx as f64;
                if x.abs() >= HALF as f64 {
                    continue;
                }
                let w = 0.5 * (1.0 + (PI * x / HALF as f64).cos());
                let arg = cutoff * x;
                let sinc = if arg.abs() < 1e-12 {
                    1.0
                } else {
                    (PI * arg).sin() / (PI * arg)
                };
                let weight = cutoff * sinc * w;
                weight_sum += weight;
                if idx >= 0 {
                    let idx_u = idx as u64;
                    if idx_u >= self.buf_start && idx_u < self.input_frames {
                        let slot = (idx_u - self.buf_start) as usize;
                        let sample = self.buf[slot * ch + c] as f64;
                        acc += sample * weight;
                    }
                }
            }
            let value = if weight_sum.abs() > 1e-12 {
                acc / weight_sum
            } else {
                0.0
            };
            out.push(value as f32);
        }
    }

    fn trim(&mut self) {
        let next_t = self.position(self.output_frames);
        let keep_from = (next_t.floor() as i64 - HALF as i64 + 1).max(0) as u64;
        if keep_from > self.buf_start {
            let drop_frames =
                (keep_from - self.buf_start).min(self.input_frames - self.buf_start) as usize;
            if drop_frames > 0 {
                let ch = self.channels as usize;
                self.buf.drain(0..drop_frames * ch);
                self.buf_start += drop_frames as u64;
            }
        }
    }
}

/// Convenience: resample a complete interleaved buffer (including tail).
pub fn resample_all(input: &[f32], in_rate: u32, out_rate: u32, channels: u16) -> Vec<f32> {
    if in_rate == out_rate {
        return input.to_vec();
    }
    let ch = channels.max(1) as usize;
    let frames = input.len() / ch;
    let expected = (frames as f64 * out_rate as f64 / in_rate as f64).round() as usize;
    let mut out = Vec::with_capacity(expected * ch);
    let mut rs = Resampler::new(in_rate, out_rate, channels);
    rs.process(input, &mut out);
    rs.finish(&mut out);
    out.truncate(expected * ch);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn sine(freq: f64, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| (TAU * freq * i as f64 / rate as f64).sin() as f32)
            .collect()
    }

    fn rms(samples: &[f32]) -> f64 {
        let sum: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
        (sum / samples.len() as f64).sqrt()
    }

    #[test]
    fn same_rate_is_passthrough() {
        let input: Vec<f32> = (0..100).map(|i| i as f32 * 0.01).collect();
        let out = resample_all(&input, 48_000, 48_000, 1);
        assert_eq!(out, input);
    }

    #[test]
    fn upsample_16k_to_48k_preserves_one_khz_tone() {
        let input = sine(1000.0, 16_000, 16_000);
        let out = resample_all(&input, 16_000, 48_000, 1);
        assert!((out.len() as i64 - 48_000).abs() <= 1, "len {}", out.len());
        let body = &out[200..out.len() - 200];
        let reference = rms(&sine(1000.0, 48_000, 48_000)[200..48_000 - 200]);
        let ratio = rms(body) / reference;
        assert!((ratio - 1.0).abs() < 0.02, "rms ratio {ratio}");
    }

    #[test]
    fn downsample_48k_to_16k_preserves_band_and_rejects_alias() {
        let pass = sine(1000.0, 48_000, 48_000);
        let out = resample_all(&pass, 48_000, 16_000, 1);
        assert!((out.len() as i64 - 16_000).abs() <= 1, "len {}", out.len());
        let body = &out[100..out.len() - 100];
        let ratio = rms(body) / rms(&sine(1000.0, 16_000, 16_000)[100..16_000 - 100]);
        assert!((ratio - 1.0).abs() < 0.05, "rms ratio {ratio}");

        // 12 kHz is above the 8 kHz Nyquist of 16 kHz: must be strongly
        // attenuated rather than folding to 4 kHz.
        let stop = sine(12_000.0, 48_000, 48_000);
        let out = resample_all(&stop, 48_000, 16_000, 1);
        let body = &out[100..out.len() - 100];
        let ratio = rms(body) / rms(&stop[100..48_000 - 100]);
        assert!(
            ratio < 0.25,
            "alias ratio {ratio} (expected strong attenuation)"
        );
    }

    #[test]
    fn upsample_24k_to_48k_and_streaming_chunks_match_one_shot() {
        let input = sine(440.0, 24_000, 2400);
        let one_shot = resample_all(&input, 24_000, 48_000, 1);
        assert!((one_shot.len() as i64 - 4800).abs() <= 1);

        let mut streaming_out = Vec::new();
        let mut rs = Resampler::new(24_000, 48_000, 1);
        for chunk in input.chunks(137) {
            rs.process(chunk, &mut streaming_out);
        }
        rs.finish(&mut streaming_out);
        streaming_out.truncate(one_shot.len());
        assert_eq!(streaming_out.len(), one_shot.len());
        for (a, b) in streaming_out.iter().zip(one_shot.iter()) {
            assert!((a - b).abs() < 1e-5, "{a} vs {b}");
        }
    }

    #[test]
    fn stereo_preserves_channels() {
        let left = sine(500.0, 48_000, 4800);
        let right = sine(1000.0, 48_000, 4800);
        let mut interleaved = Vec::with_capacity(9600);
        for (l, r) in left.iter().zip(right.iter()) {
            interleaved.push(*l);
            interleaved.push(*r);
        }
        let out = resample_all(&interleaved, 48_000, 16_000, 2);
        assert_eq!(out.len() % 2, 0);
        let out_left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let out_right: Vec<f32> = out.iter().skip(1).step_by(2).copied().collect();
        let ratio_l = rms(&out_left[50..out_left.len() - 50])
            / rms(&sine(500.0, 16_000, out_left.len())[50..out_left.len() - 50]);
        let ratio_r = rms(&out_right[50..out_right.len() - 50])
            / rms(&sine(1000.0, 16_000, out_right.len())[50..out_right.len() - 50]);
        assert!((ratio_l - 1.0).abs() < 0.05, "left {ratio_l}");
        assert!((ratio_r - 1.0).abs() < 0.05, "right {ratio_r}");
    }
}
