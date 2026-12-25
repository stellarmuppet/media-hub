//! Audio device backend boundary and simulated backend.

use media_hub_protocol::audio::{DeviceInfo, DeviceKind};

use crate::format::{AudioFormat, CANONICAL_SAMPLE_RATE};

/// Description of the active audio backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendInfo {
    pub name: String,
    pub simulated: bool,
    pub detail: String,
}

impl BackendInfo {
    pub fn simulated(detail: impl Into<String>) -> Self {
        Self {
            name: "simulated".to_owned(),
            simulated: true,
            detail: detail.into(),
        }
    }

    pub fn pipewire(detail: impl Into<String>) -> Self {
        Self {
            name: "pipewire".to_owned(),
            simulated: false,
            detail: detail.into(),
        }
    }
}

/// Device backend boundary. `audio-pipewire` implements real devices through
/// its runtime session; [`SimulatedBackend`] is the deterministic, device-free
/// backend used in tests and when PipeWire is not available.
pub trait Backend: Send {
    fn name(&self) -> &'static str;
    fn is_simulated(&self) -> bool {
        false
    }
    fn canonical_format(&self) -> AudioFormat {
        AudioFormat::CANONICAL
    }
    /// Devices visible to the hub.
    fn devices(&self) -> Vec<DeviceInfo>;
    /// Whether the virtual content sink node is exported by this backend.
    fn content_sink_exported(&self) -> bool {
        false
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

    fn devices(&self) -> Vec<DeviceInfo> {
        default_local_devices()
    }
}

/// The always-present local aliases `source:local.default` / `sink:local.default`.
pub fn default_local_devices() -> Vec<DeviceInfo> {
    vec![
        DeviceInfo {
            id: "local.default".to_owned(),
            name: "default".to_owned(),
            description: "default local source".to_owned(),
            kind: DeviceKind::Source,
            is_default: true,
            node_id: None,
        },
        DeviceInfo {
            id: "local.default".to_owned(),
            name: "default".to_owned(),
            description: "default local sink".to_owned(),
            kind: DeviceKind::Sink,
            is_default: true,
            node_id: None,
        },
    ]
}

/// Discovered source/sink devices.
#[derive(Debug, Clone, Default)]
pub struct DeviceDirectory {
    pub sources: Vec<DeviceInfo>,
    pub sinks: Vec<DeviceInfo>,
}

impl DeviceDirectory {
    pub fn simulated() -> Self {
        let all = default_local_devices();
        Self {
            sources: all
                .iter()
                .filter(|d| d.kind == DeviceKind::Source)
                .cloned()
                .collect(),
            sinks: all
                .into_iter()
                .filter(|d| d.kind == DeviceKind::Sink)
                .collect(),
        }
    }

    pub fn from_devices(devices: &[DeviceInfo]) -> Self {
        let mut dir = Self::simulated();
        for device in devices {
            if device.id == "local.default" {
                continue;
            }
            let list = match device.kind {
                DeviceKind::Source => &mut dir.sources,
                DeviceKind::Sink => &mut dir.sinks,
            };
            if !list.iter().any(|d| d.id == device.id) {
                list.push(device.clone());
            }
        }
        dir
    }

    pub fn find_source(&self, id_or_name: &str) -> Option<&DeviceInfo> {
        self.sources
            .iter()
            .find(|d| d.id == id_or_name || d.name == id_or_name)
    }

    pub fn find_sink(&self, id_or_name: &str) -> Option<&DeviceInfo> {
        self.sinks
            .iter()
            .find(|d| d.id == id_or_name || d.name == id_or_name)
    }

    pub fn default_source(&self) -> &str {
        "source:local.default"
    }

    pub fn default_sink(&self) -> &str {
        "sink:local.default"
    }
}

pub fn audio_format_info() -> media_hub_protocol::audio::AudioFormatInfo {
    media_hub_protocol::audio::AudioFormatInfo {
        sample_rate: CANONICAL_SAMPLE_RATE,
        channels: 2,
        sample_format: "f32".to_owned(),
        analysis_sample_rate: crate::format::ANALYSIS_SAMPLE_RATE,
        quantum_frames: crate::format::CONTROL_QUANTUM_FRAMES as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_backend_provides_local_default_devices() {
        let backend = SimulatedBackend;
        assert_eq!(backend.name(), "simulated");
        assert!(backend.is_simulated());
        assert!(!backend.content_sink_exported());
        let devices = backend.devices();
        assert!(devices
            .iter()
            .any(|d| d.kind == DeviceKind::Source && d.id == "local.default"));
        assert!(devices
            .iter()
            .any(|d| d.kind == DeviceKind::Sink && d.id == "local.default" && d.is_default));
        assert_eq!(backend.canonical_format(), AudioFormat::CANONICAL);
    }

    #[test]
    fn directory_keeps_defaults_and_adds_devices() {
        let extra = DeviceInfo {
            id: "local.mic".into(),
            name: "mic".into(),
            description: "Test mic".into(),
            kind: DeviceKind::Source,
            is_default: false,
            node_id: Some(7),
        };
        let dir = DeviceDirectory::from_devices(&[extra]);
        assert!(dir.find_source("local.default").is_some());
        assert!(dir.find_source("local.mic").is_some());
        assert!(dir.find_source("mic").is_some());
        assert!(dir.find_sink("local.default").is_some());
    }
}
