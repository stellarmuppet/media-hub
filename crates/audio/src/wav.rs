//! Minimal RIFF/WAVE reader and PCM16 writer (no external dependencies).
//!
//! Reader supports mono/stereo (up to 8 channels) PCM 8/16/24/32-bit,
//! IEEE float 32/64-bit, and WAVE_FORMAT_EXTENSIBLE. Writer emits canonical
//! 16-bit PCM WAV at the given rate/channels.

use std::io;
use std::path::Path;

use crate::format::{f32_to_i16, i16_to_f32};

#[derive(Debug, Clone, PartialEq)]
pub struct WavData {
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved F32 samples in `[-1, 1]`.
    pub samples: Vec<f32>,
}

impl WavData {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1) as usize
    }

    pub fn duration_seconds(&self) -> f64 {
        if self.sample_rate == 0 {
            0.0
        } else {
            self.frames() as f64 / self.sample_rate as f64
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WavError {
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    #[error("invalid WAV: {0}")]
    Invalid(String),
}

/// Parse a WAV file from bytes.
pub fn decode_wav(bytes: &[u8]) -> Result<WavData, WavError> {
    let invalid = |msg: &str| WavError::Invalid(msg.to_owned());
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(invalid("missing RIFF/WAVE header"));
    }
    let mut pos = 12usize;
    let mut fmt: Option<(u16, u16, u32, u16, u16)> = None; // format, channels, rate, block_align, bits
    let mut data: Option<&[u8]> = None;
    // For WAVE_FORMAT_EXTENSIBLE, the real format code is in the subformat GUID.
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body_start = pos + 8;
        let body_end = body_start
            .checked_add(size)
            .ok_or_else(|| invalid("chunk size overflow"))?;
        if body_end > bytes.len() {
            // Truncated trailing data: accept if we already have fmt and this is data.
            if id == b"data" && fmt.is_some() {
                data = Some(&bytes[body_start..]);
                break;
            }
            return Err(invalid("chunk extends past end of file"));
        }
        let body = &bytes[body_start..body_end];
        match id {
            b"fmt " => {
                if body.len() < 16 {
                    return Err(invalid("fmt chunk too short"));
                }
                let mut format = u16::from_le_bytes(body[0..2].try_into().unwrap());
                let channels = u16::from_le_bytes(body[2..4].try_into().unwrap());
                let sample_rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
                let block_align = u16::from_le_bytes(body[12..14].try_into().unwrap());
                let bits = u16::from_le_bytes(body[14..16].try_into().unwrap());
                if format == 0xFFFE && body.len() >= 40 {
                    format = u16::from_le_bytes(body[24..26].try_into().unwrap());
                }
                fmt = Some((format, channels, sample_rate, block_align, bits));
            }
            b"data" => data = Some(body),
            _ => {}
        }
        pos = body_end + (size % 2);
    }
    let (format, channels, sample_rate, block_align, bits) =
        fmt.ok_or_else(|| invalid("missing fmt chunk"))?;
    let data = data.ok_or_else(|| invalid("missing data chunk"))?;
    if channels == 0 || channels > 8 {
        return Err(invalid("unsupported channel count"));
    }
    if sample_rate == 0 {
        return Err(invalid("zero sample rate"));
    }
    let bytes_per_sample = (bits / 8) as usize;
    if bytes_per_sample == 0 {
        return Err(invalid("zero bits per sample"));
    }
    let frame_bytes = bytes_per_sample * channels as usize;
    if block_align > 0 && block_align as usize != frame_bytes {
        // Trust the computed frame size when consistent with bits; reject oddities.
        if !frame_bytes.is_multiple_of(block_align as usize)
            || block_align as usize * channels as usize != frame_bytes
        {
            return Err(invalid("inconsistent block alignment"));
        }
    }
    let frames = data.len() / frame_bytes;
    let mut samples = Vec::with_capacity(frames * channels as usize);
    for frame in data[..frames * frame_bytes].chunks_exact(frame_bytes) {
        for ch in 0..channels as usize {
            let sample = &frame[ch * bytes_per_sample..(ch + 1) * bytes_per_sample];
            let value = match (format, bits) {
                (1, 8) => (sample[0] as f32 - 128.0) / 128.0,
                (1, 16) => i16_to_f32(i16::from_le_bytes(sample.try_into().unwrap())),
                (1, 24) => {
                    let raw = i32::from_le_bytes([0, sample[0], sample[1], sample[2]]) >> 8;
                    raw as f32 / 8_388_608.0
                }
                (1, 32) => {
                    let raw = i32::from_le_bytes(sample.try_into().unwrap());
                    raw as f32 / 2_147_483_648.0
                }
                (3, 32) => f32::from_le_bytes(sample.try_into().unwrap()),
                (3, 64) => f64::from_le_bytes(sample.try_into().unwrap()) as f32,
                _ => {
                    return Err(WavError::Invalid(format!(
                        "unsupported WAV format {format} with {bits} bits"
                    )))
                }
            };
            samples.push(value);
        }
    }
    Ok(WavData {
        sample_rate,
        channels,
        samples,
    })
}

pub fn read_wav(path: &Path) -> Result<WavData, WavError> {
    let bytes = std::fs::read(path)?;
    decode_wav(&bytes)
}

/// Encode interleaved F32 samples as a canonical 16-bit PCM WAV.
pub fn encode_wav_pcm16(data: &WavData) -> Vec<u8> {
    let channels = data.channels.max(1);
    let frames = data.samples.len() / channels as usize;
    let data_bytes = frames * channels as usize * 2;
    let mut out = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_bytes) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&data.sample_rate.to_le_bytes());
    let byte_rate = data.sample_rate * channels as u32 * 2;
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for &sample in &data.samples[..frames * channels as usize] {
        out.extend_from_slice(&f32_to_i16(sample).to_le_bytes());
    }
    out
}

/// Write a 16-bit PCM WAV file; returns bytes written.
pub fn write_wav_pcm16(path: &Path, data: &WavData) -> Result<u64, WavError> {
    let bytes = encode_wav_pcm16(data);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, &bytes)?;
    Ok(bytes.len() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_data() -> WavData {
        let frames = 480;
        let samples = (0..frames)
            .flat_map(|i| {
                let t = i as f32 / 48_000.0;
                let left = (t * 440.0 * std::f32::consts::TAU).sin() * 0.5;
                let right = (t * 880.0 * std::f32::consts::TAU).sin() * 0.25;
                [left, right]
            })
            .collect();
        WavData {
            sample_rate: 48_000,
            channels: 2,
            samples,
        }
    }

    #[test]
    fn pcm16_roundtrip_preserves_rate_channels_and_signal() {
        let data = sample_data();
        let bytes = encode_wav_pcm16(&data);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let back = decode_wav(&bytes).unwrap();
        assert_eq!(back.sample_rate, 48_000);
        assert_eq!(back.channels, 2);
        assert_eq!(back.samples.len(), data.samples.len());
        assert_eq!(back.frames(), data.frames());
        assert!((back.duration_seconds() - 0.01).abs() < 1e-9);
        for (a, b) in data.samples.iter().zip(back.samples.iter()) {
            assert!((a - b).abs() < 1.0 / 32768.0 + 1e-6, "{a} vs {b}");
        }
    }

    #[test]
    fn decodes_mono_pcm16_and_f32_float() {
        // Mono PCM16 at 16 kHz: hand-built header + 4 samples.
        let samples: [i16; 4] = [0, 16384, -16384, 32767];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + 8).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&8u32.to_le_bytes());
        for s in samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        let decoded = decode_wav(&wav).unwrap();
        assert_eq!(decoded.sample_rate, 16_000);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.samples.len(), 4);
        assert!((decoded.samples[1] - 0.5).abs() < 1e-6);

        // Float32 WAV.
        let fdata = WavData {
            sample_rate: 24_000,
            channels: 1,
            samples: vec![0.1, -0.25, 0.75],
        };
        let mut fwav = Vec::new();
        fwav.extend_from_slice(b"RIFF");
        fwav.extend_from_slice(&(36u32 + 12).to_le_bytes());
        fwav.extend_from_slice(b"WAVE");
        fwav.extend_from_slice(b"fmt ");
        fwav.extend_from_slice(&16u32.to_le_bytes());
        fwav.extend_from_slice(&3u16.to_le_bytes());
        fwav.extend_from_slice(&1u16.to_le_bytes());
        fwav.extend_from_slice(&24_000u32.to_le_bytes());
        fwav.extend_from_slice(&(24_000u32 * 4).to_le_bytes());
        fwav.extend_from_slice(&4u16.to_le_bytes());
        fwav.extend_from_slice(&32u16.to_le_bytes());
        fwav.extend_from_slice(b"data");
        fwav.extend_from_slice(&12u32.to_le_bytes());
        for s in &fdata.samples {
            fwav.extend_from_slice(&s.to_le_bytes());
        }
        let decoded = decode_wav(&fwav).unwrap();
        assert_eq!(decoded.sample_rate, 24_000);
        assert_eq!(decoded.channels, 1);
        for (a, b) in fdata.samples.iter().zip(decoded.samples.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode_wav(b"not a wav file").is_err());
        assert!(decode_wav(b"RIFF\0\0\0\0WAVEjunk").is_err());
    }

    #[test]
    fn write_and_read_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested/take.wav");
        let data = WavData {
            sample_rate: 48_000,
            channels: 1,
            samples: vec![0.0, 0.5, -0.5, 1.0],
        };
        let bytes = write_wav_pcm16(&path, &data).unwrap();
        assert!(bytes > 44);
        let back = read_wav(&path).unwrap();
        assert_eq!(back.sample_rate, 48_000);
        assert_eq!(back.channels, 1);
        assert_eq!(back.samples.len(), 4);
    }
}
