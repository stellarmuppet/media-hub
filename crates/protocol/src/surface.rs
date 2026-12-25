//! `mh.surface.v1` binary audio frame header (24 bytes, little-endian).

use crate::ids::{Generation, StreamId};
use serde::{Deserialize, Serialize};

pub const SURFACE_HEADER_BYTES: usize = 24;
pub const SURFACE_FRAME_VERSION: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum SurfaceFrameKind {
    Input = 1,
    Output = 2,
}

impl SurfaceFrameKind {
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum SurfaceSampleFormat {
    Pcm16Le = 1,
}

impl SurfaceSampleFormat {
    pub fn as_u8(self) -> u8 {
        self as u8
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SurfaceFrameError {
    #[error("surface frame truncated: need {SURFACE_HEADER_BYTES} header bytes, got {0}")]
    Truncated(usize),
    #[error("unsupported surface frame version {0}")]
    Version(u8),
    #[error("unknown surface frame kind {0}")]
    Kind(u8),
    #[error("unknown surface sample format {0}")]
    Format(u8),
}

/// Header of one binary surface audio frame; payload follows immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfaceFrameHeader {
    pub version: u8,
    pub kind: SurfaceFrameKind,
    pub format: SurfaceSampleFormat,
    pub channels: u8,
    pub sample_rate: u32,
    pub stream_id: StreamId,
    pub generation: Generation,
    pub start_frame: u64,
}

impl SurfaceFrameHeader {
    pub fn new(
        kind: SurfaceFrameKind,
        channels: u8,
        sample_rate: u32,
        stream_id: StreamId,
        generation: Generation,
        start_frame: u64,
    ) -> Self {
        Self {
            version: SURFACE_FRAME_VERSION,
            kind,
            format: SurfaceSampleFormat::Pcm16Le,
            channels,
            sample_rate,
            stream_id,
            generation,
            start_frame,
        }
    }

    /// Encode the 24-byte little-endian header.
    pub fn encode(&self) -> [u8; SURFACE_HEADER_BYTES] {
        let mut out = [0u8; SURFACE_HEADER_BYTES];
        out[0] = self.version;
        out[1] = self.kind.as_u8();
        out[2] = self.format.as_u8();
        out[3] = self.channels;
        out[4..8].copy_from_slice(&self.sample_rate.to_le_bytes());
        out[8..12].copy_from_slice(&self.stream_id.0.to_le_bytes());
        out[12..16].copy_from_slice(&self.generation.to_le_bytes());
        out[16..24].copy_from_slice(&self.start_frame.to_le_bytes());
        out
    }

    /// Decode a header from at least 24 bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, SurfaceFrameError> {
        if bytes.len() < SURFACE_HEADER_BYTES {
            return Err(SurfaceFrameError::Truncated(bytes.len()));
        }
        let version = bytes[0];
        if version != SURFACE_FRAME_VERSION {
            return Err(SurfaceFrameError::Version(version));
        }
        let kind = match bytes[1] {
            1 => SurfaceFrameKind::Input,
            2 => SurfaceFrameKind::Output,
            other => return Err(SurfaceFrameError::Kind(other)),
        };
        let format = match bytes[2] {
            1 => SurfaceSampleFormat::Pcm16Le,
            other => return Err(SurfaceFrameError::Format(other)),
        };
        let channels = bytes[3];
        let sample_rate = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let stream_id = StreamId(u32::from_le_bytes([
            bytes[8], bytes[9], bytes[10], bytes[11],
        ]));
        let generation = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let start_frame = u64::from_le_bytes([
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
        ]);
        Ok(Self {
            version,
            kind,
            format,
            channels,
            sample_rate,
            stream_id,
            generation,
            start_frame,
        })
    }
}
