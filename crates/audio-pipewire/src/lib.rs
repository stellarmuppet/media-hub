//! PipeWire backend for the media-hub audio plane (design §2.3).
//!
//! A dedicated session thread owns all PipeWire objects (ThreadLoop, context,
//! core, capture/playback streams, and the virtual content sink node
//! `media_hub.content`). Real-time stream callbacks only run the lock-free
//! `rt_*` functions over preallocated SPSC rings: no allocation, no locks,
//! no I/O (asserted by a counting-allocator test).
//!
//! The hub's engine thread drains the capture/content rings and pushes
//! rendered 48 kHz F32 stereo frames into the playback ring every 10 ms.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use media_hub_audio::format::{CANONICAL_SAMPLE_RATE, CONTROL_QUANTUM_FRAMES};
use media_hub_audio::ring::SpscRing;
use media_hub_audio::{DeviceInfo, DeviceKind};
use pipewire as pw;
use pw::properties::properties;
use pw::proxy::{Listener as ProxyListenerTrait, ProxyT};
use pw::spa;
use pw::spa::param::format::{MediaSubtype, MediaType};
use pw::spa::param::format_utils;
use pw::spa::pod::Pod;
use pw::types::ObjectType;

#[derive(Debug, thiserror::Error)]
pub enum PipeWireError {
    #[error("PipeWire connection failed: {0}")]
    Connect(String),
    #[error("PipeWire stream setup failed: {0}")]
    Stream(String),
    #[error("invalid PipeWire configuration: {0}")]
    Config(String),
    #[error("PipeWire session timed out: {0}")]
    Timeout(String),
}

/// Configuration for a PipeWire session.
#[derive(Debug, Clone)]
pub struct PipeWireConfig {
    /// Name of the virtual content sink node (default `media_hub.content`).
    pub content_sink_name: String,
    /// Optional capture device selector: `local.default` (system default) or
    /// `local.<node.name>` / `<node.name>`.
    pub default_source: Option<String>,
    /// Optional playback device selector (same shape as `default_source`).
    pub default_sink: Option<String>,
}

impl Default for PipeWireConfig {
    fn default() -> Self {
        Self {
            content_sink_name: "media_hub.content".to_owned(),
            default_source: None,
            default_sink: None,
        }
    }
}

/// Ring endpoints shared between the PipeWire callbacks (real-time side) and
/// the hub's engine thread.
#[derive(Clone)]
pub struct PipeWireEndpoints {
    /// Capture (mono 48 kHz F32 samples): producer = RT callback.
    pub capture: Arc<SpscRing>,
    /// Playback (stereo interleaved 48 kHz F32 samples): consumer = RT callback.
    pub playback: Arc<SpscRing>,
    /// Content sink (stereo interleaved 48 kHz F32 samples): producer = RT callback.
    pub content: Arc<SpscRing>,
}

impl PipeWireEndpoints {
    pub fn new() -> Self {
        // 1 s capture, 8 quanta playback (80 ms), 1 s content (stereo).
        Self {
            capture: Arc::new(SpscRing::new(CANONICAL_SAMPLE_RATE as usize)),
            // 16 engine quanta = 800 ms? No: 16 * 480 frames = 7680 frames =
            // 160 ms of stereo playback buffering (covers PipeWire 1024-frame
            // chunks plus the hub's 4-quantum prefill target with headroom).
            playback: Arc::new(SpscRing::new(CONTROL_QUANTUM_FRAMES * 2 * 16)),
            content: Arc::new(SpscRing::new(CANONICAL_SAMPLE_RATE as usize * 2)),
        }
    }
}

impl Default for PipeWireEndpoints {
    fn default() -> Self {
        Self::new()
    }
}

/// Information discovered while starting the session.
#[derive(Debug, Clone)]
pub struct PipeWireInfo {
    pub devices: Vec<DeviceInfo>,
    pub default_source_node: Option<String>,
    pub default_sink_node: Option<String>,
    pub capture_target: Option<String>,
    pub playback_target: Option<String>,
    pub content_sink_exported: bool,
    pub detail: String,
    /// Live count of playback frames silence-filled on ring underrun.
    pub playback_underruns: Arc<AtomicU64>,
}

/// Handle to a running PipeWire session thread. Dropping it shuts the session
/// down (streams disconnected, thread loop stopped, thread joined).
pub struct PipeWireSession {
    shutdown: Option<Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
    pub info: PipeWireInfo,
}

impl PipeWireSession {
    /// Start a PipeWire session. Blocks until the session thread connected and
    /// set up its streams (or failed).
    pub fn start(
        config: PipeWireConfig,
        endpoints: PipeWireEndpoints,
    ) -> Result<Self, PipeWireError> {
        let (ready_tx, ready_rx) = sync_channel::<Result<PipeWireInfo, PipeWireError>>(1);
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let join = std::thread::Builder::new()
            .name("media-hub-pipewire".to_owned())
            .spawn(move || {
                session_thread(config, endpoints, ready_tx, shutdown_rx);
            })
            .map_err(|err| PipeWireError::Connect(format!("failed to spawn thread: {err}")))?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(info)) => Ok(Self {
                shutdown: Some(shutdown_tx),
                join: Some(join),
                info,
            }),
            Ok(Err(err)) => {
                let _ = join.join();
                Err(err)
            }
            Err(_) => {
                let _ = shutdown_tx.send(());
                let _ = join.join();
                Err(PipeWireError::Timeout(
                    "session thread did not become ready within 5 s".to_owned(),
                ))
            }
        }
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for PipeWireSession {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

// ---------------------------------------------------------------------------
// Real-time callback kernels (called from PipeWire process callbacks).
// No allocation, no locks, no I/O: only SPSC ring operations and arithmetic.
// ---------------------------------------------------------------------------

/// Push interleaved F32LE capture frames into the mono capture ring. If the
/// stream negotiated more than one channel, channels are averaged to mono.
/// Returns frames pushed.
pub fn rt_capture_interleaved(bytes: &[u8], channels: usize, ring: &SpscRing) -> usize {
    if channels == 0 {
        return 0;
    }
    let frame_bytes = 4 * channels;
    let frames = bytes.len() / frame_bytes;
    let mut pushed = 0;
    for f in 0..frames {
        let base = f * frame_bytes;
        let sample = if channels == 1 {
            let mut b = [0u8; 4];
            b.copy_from_slice(&bytes[base..base + 4]);
            f32::from_le_bytes(b)
        } else {
            let mut sum = 0.0_f32;
            for c in 0..channels {
                let off = base + c * 4;
                let mut b = [0u8; 4];
                b.copy_from_slice(&bytes[off..off + 4]);
                sum += f32::from_le_bytes(b);
            }
            sum / channels as f32
        };
        if !ring.try_push(sample) {
            break;
        }
        pushed += 1;
    }
    pushed
}

/// Fill an interleaved F32LE playback buffer from the stereo playback ring.
/// On underrun the frame is filled with silence. Returns `(frames_written,
/// underrun_frames)`.
pub fn rt_fill_playback_interleaved(
    bytes: &mut [u8],
    channels: usize,
    ring: &SpscRing,
) -> (usize, usize) {
    if channels == 0 {
        return (0, 0);
    }
    let frame_bytes = 4 * channels;
    let frames = bytes.len() / frame_bytes;
    let mut underruns = 0;
    for f in 0..frames {
        let base = f * frame_bytes;
        match channels {
            1 => {
                let (left, right) = match (ring.try_pop(), ring.try_pop()) {
                    (Some(l), Some(r)) => (l, r),
                    (l, r) => {
                        // Put back a half-popped frame is impossible; treat
                        // missing as underrun silence.
                        let _ = (l, r);
                        underruns += 1;
                        (0.0, 0.0)
                    }
                };
                let mono = 0.5 * (left + right);
                let b = mono.to_le_bytes();
                bytes[base..base + 4].copy_from_slice(&b);
            }
            2 => {
                let left = ring.try_pop();
                let right = ring.try_pop();
                match (left, right) {
                    (Some(l), Some(r)) => {
                        bytes[base..base + 4].copy_from_slice(&l.to_le_bytes());
                        bytes[base + 4..base + 8].copy_from_slice(&r.to_le_bytes());
                    }
                    _ => {
                        underruns += 1;
                        bytes[base..base + 8].fill(0);
                    }
                }
            }
            n => {
                let mut ok = true;
                for c in 0..n {
                    match ring.try_pop() {
                        Some(v) => {
                            let off = base + c * 4;
                            bytes[off..off + 4].copy_from_slice(&v.to_le_bytes());
                        }
                        None => {
                            ok = false;
                            let off = base + c * 4;
                            bytes[off..off + 4].fill(0);
                        }
                    }
                }
                if !ok {
                    underruns += 1;
                }
            }
        }
    }
    (frames, underruns)
}

/// Push interleaved content-sink frames (normally stereo) into the stereo
/// content ring. Returns frames pushed.
pub fn rt_content_interleaved(bytes: &[u8], channels: usize, ring: &SpscRing) -> usize {
    if channels == 0 {
        return 0;
    }
    let frame_bytes = 4 * channels;
    let frames = bytes.len() / frame_bytes;
    let mut pushed = 0;
    for f in 0..frames {
        let base = f * frame_bytes;
        let (l, r) = match channels {
            1 => {
                let mut b = [0u8; 4];
                b.copy_from_slice(&bytes[base..base + 4]);
                let v = f32::from_le_bytes(b);
                (v, v)
            }
            2 => {
                let mut bl = [0u8; 4];
                bl.copy_from_slice(&bytes[base..base + 4]);
                let mut br = [0u8; 4];
                br.copy_from_slice(&bytes[base + 4..base + 8]);
                (f32::from_le_bytes(bl), f32::from_le_bytes(br))
            }
            n => {
                let mut sum = 0.0_f32;
                for c in 0..n {
                    let off = base + c * 4;
                    let mut b = [0u8; 4];
                    b.copy_from_slice(&bytes[off..off + 4]);
                    sum += f32::from_le_bytes(b);
                }
                let v = sum / n as f32;
                (v, v)
            }
        };
        if ring.available() < 2 {
            break;
        }
        let _ = ring.try_push(l);
        let _ = ring.try_push(r);
        pushed += 1;
    }
    pushed
}

// ---------------------------------------------------------------------------
// PipeWire helpers
// ---------------------------------------------------------------------------

/// Upper bound on frames filled per playback callback (graph quantum).
pub const PLAYBACK_MAX_FRAMES: usize = 1024;

fn audio_info_param(rate: u32, channels: u32) -> Vec<u8> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(rate);
    info.set_channels(channels);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    if channels == 1 {
        position[0] = libspa_sys::SPA_AUDIO_CHANNEL_MONO;
    } else if channels >= 2 {
        position[0] = libspa_sys::SPA_AUDIO_CHANNEL_FL;
        position[1] = libspa_sys::SPA_AUDIO_CHANNEL_FR;
    }
    info.set_position(position);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .expect("serialize audio format pod")
    .0
    .into_inner()
}

fn negotiated_channels(param: &Pod) -> Option<u32> {
    let (media_type, media_subtype) = format_utils::parse_format(param).ok()?;
    if media_type != MediaType::Audio || media_subtype != MediaSubtype::Raw {
        return None;
    }
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.parse(param).ok()?;
    Some(info.channels())
}

fn to_pipewire_err(err: pw::Error, context: &str) -> PipeWireError {
    PipeWireError::Connect(format!("{context}: {err}"))
}

// ---------------------------------------------------------------------------
// Device discovery (separate short-lived main loop on the session thread)
// ---------------------------------------------------------------------------

/// (global id, node.name, description, nick, kind)
type DiscoveredNode = (u32, String, String, String, DeviceKind);

struct Discovery {
    nodes: Vec<DiscoveredNode>,

    default_sink: Option<String>,
    default_source: Option<String>,
}

fn discover_devices(timeout: Duration) -> Result<Discovery, PipeWireError> {
    let mainloop = pw::main_loop::MainLoopRc::new(None)
        .map_err(|e| to_pipewire_err(e, "create discovery main loop"))?;
    let context = pw::context::ContextRc::new(&mainloop, None)
        .map_err(|e| to_pipewire_err(e, "create discovery context"))?;
    let core = context
        .connect_rc(None)
        .map_err(|e| to_pipewire_err(e, "connect to PipeWire"))?;
    let registry = core
        .get_registry_rc()
        .map_err(|e| to_pipewire_err(e, "get registry"))?;

    let nodes: Rc<RefCell<Vec<DiscoveredNode>>> = Rc::new(RefCell::new(Vec::new()));
    let defaults = Rc::new(RefCell::new((None::<String>, None::<String>)));
    // Keep metadata proxies and listeners alive until discovery completes.
    let keep_proxies: Rc<RefCell<Vec<Box<dyn ProxyT>>>> = Rc::new(RefCell::new(Vec::new()));
    let keep_listeners: Rc<RefCell<Vec<Box<dyn ProxyListenerTrait>>>> =
        Rc::new(RefCell::new(Vec::new()));

    let nodes_cb = nodes.clone();
    let defaults_cb = defaults.clone();
    let proxies_cb = keep_proxies.clone();
    let listeners_cb = keep_listeners.clone();
    let registry_weak = registry.downgrade();
    let _listener = registry
        .add_listener_local()
        .global(move |obj| {
            if obj.type_ == ObjectType::Node {
                let Some(props) = obj.props else {
                    return;
                };
                let get = |key: &str| props.as_ref().get(key).map(str::to_owned);
                let class = get("media.class").unwrap_or_default();
                let kind = match class.as_str() {
                    "Audio/Sink" => DeviceKind::Sink,
                    "Audio/Source" => DeviceKind::Source,
                    _ => return,
                };
                let name = get("node.name").unwrap_or_default();
                if name.is_empty() || name.starts_with("media-hub-") {
                    return;
                }
                let description = get("node.description")
                    .or_else(|| get("node.nick"))
                    .unwrap_or_else(|| name.clone());
                let nick = get("node.nick").unwrap_or_default();
                nodes_cb
                    .borrow_mut()
                    .push((obj.id, name, description, nick, kind));
            } else if obj.type_ == ObjectType::Metadata {
                let Some(props) = obj.props else {
                    return;
                };
                if props.as_ref().get("metadata.name") != Some("default") {
                    return;
                }
                let Some(registry) = registry_weak.upgrade() else {
                    return;
                };
                if let Ok(metadata) = registry.bind::<pw::metadata::Metadata, _>(obj) {
                    let defaults_cb2 = defaults_cb.clone();
                    let listener = metadata
                        .add_listener_local()
                        .property(move |_subject, key, _type, value| {
                            let (Some(key), Some(value)) = (key, value) else {
                                return 0;
                            };
                            let name = serde_json::from_str::<serde_json::Value>(value)
                                .ok()
                                .and_then(|v| {
                                    v.get("name").and_then(|n| n.as_str()).map(str::to_owned)
                                });
                            let Some(name) = name else {
                                return 0;
                            };
                            let mut d = defaults_cb2.borrow_mut();
                            match key {
                                "default.audio.sink" => d.0 = Some(name),
                                "default.audio.source" => d.1 = Some(name),
                                _ => {}
                            }
                            0
                        })
                        .register();
                    listeners_cb.borrow_mut().push(Box::new(listener));
                    proxies_cb.borrow_mut().push(Box::new(metadata));
                }
            }
        })
        .register();

    let start = Instant::now();
    while start.elapsed() < timeout {
        mainloop
            .loop_()
            .iterate(pw::loop_::Timeout::Finite(Duration::from_millis(20)));
    }

    // Drop listeners before owning proxies.
    drop(keep_listeners);
    drop(keep_proxies);
    drop(_listener);

    let (default_sink, default_source) = {
        let d = defaults.borrow();
        (d.0.clone(), d.1.clone())
    };
    let nodes = nodes.borrow().clone();
    Ok(Discovery {
        nodes,
        default_sink,
        default_source,
    })
}

fn build_devices(discovery: &Discovery) -> Vec<DeviceInfo> {
    let mut devices = media_hub_audio::backend::default_local_devices();
    for (id, name, description, _nick, kind) in &discovery.nodes {
        let is_default = match kind {
            DeviceKind::Sink => discovery.default_sink.as_deref() == Some(name.as_str()),
            DeviceKind::Source => discovery.default_source.as_deref() == Some(name.as_str()),
        };
        devices.push(DeviceInfo {
            id: format!("local.{name}"),
            name: name.clone(),
            description: description.clone(),
            kind: *kind,
            is_default,
            node_id: Some(*id),
        });
    }
    devices
}

fn resolve_target_node(
    devices: &[DeviceInfo],
    selector: Option<&str>,
    kind: DeviceKind,
    what: &str,
) -> Result<Option<u32>, PipeWireError> {
    let Some(selector) = selector else {
        return Ok(None);
    };
    let selector = selector.trim();
    if selector.is_empty() || selector == "local.default" || selector == "default" {
        return Ok(None);
    }
    let stripped = selector
        .strip_prefix("source:")
        .or_else(|| selector.strip_prefix("sink:"))
        .unwrap_or(selector);
    let suffix = stripped.strip_prefix("local.").unwrap_or(stripped);
    for device in devices.iter().filter(|d| d.kind == kind) {
        if device.id == stripped
            || device.id == format!("local.{suffix}")
            || device.name == stripped
            || device.name == suffix
        {
            if let Some(node_id) = device.node_id {
                return Ok(Some(node_id));
            }
        }
    }
    Err(PipeWireError::Config(format!(
        "unknown {what} selector '{selector}' (try `media-hub audio devices`)"
    )))
}

// ---------------------------------------------------------------------------
// Stream user data + callbacks
// ---------------------------------------------------------------------------

struct CaptureData {
    ring: Arc<SpscRing>,
    channels: u32,
}

struct PlaybackData {
    ring: Arc<SpscRing>,
    channels: u32,
    underruns: Arc<AtomicU64>,
    blocks: Arc<AtomicU64>,
}

struct ContentData {
    ring: Arc<SpscRing>,
    channels: u32,
    overflow_frames: Arc<AtomicU64>,
}

fn session_thread(
    config: PipeWireConfig,
    endpoints: PipeWireEndpoints,
    ready_tx: std::sync::mpsc::SyncSender<Result<PipeWireInfo, PipeWireError>>,
    shutdown_rx: Receiver<()>,
) {
    match run_session(config, endpoints) {
        Ok((info, session_handle)) => {
            if ready_tx.send(Ok(info)).is_err() {
                session_handle.shutdown();
                return;
            }
            let _ = shutdown_rx.recv();
            session_handle.shutdown();
        }
        Err(err) => {
            let _ = ready_tx.send(Err(err));
        }
    }
}

struct SessionObjects {
    thread_loop: pw::thread_loop::ThreadLoopRc,
    listeners: Vec<Box<dyn std::any::Any>>,
    streams: Vec<pw::stream::StreamRc>,
    #[allow(dead_code)]
    core: pw::core::CoreRc,
    #[allow(dead_code)]
    context: pw::context::ContextRc,
}

impl SessionObjects {
    fn shutdown(self) {
        // All PipeWire object destruction must happen while holding the
        // thread-loop lock; then stop the loop without holding it.
        {
            let _guard = self.thread_loop.lock();
            drop(self.listeners);
            drop(self.streams);
            drop(self.core);
            drop(self.context);
        }
        self.thread_loop.stop();
    }
}

fn run_session(
    config: PipeWireConfig,
    endpoints: PipeWireEndpoints,
) -> Result<(PipeWireInfo, SessionObjects), PipeWireError> {
    pw::init();
    if config.content_sink_name.trim().is_empty() {
        return Err(PipeWireError::Config(
            "content sink name must not be empty".to_owned(),
        ));
    }
    let discovery = discover_devices(Duration::from_millis(250))?;
    let devices = build_devices(&discovery);
    let capture_target = resolve_target_node(
        &devices,
        config.default_source.as_deref(),
        DeviceKind::Source,
        "audio source",
    )?;
    let playback_target = resolve_target_node(
        &devices,
        config.default_sink.as_deref(),
        DeviceKind::Sink,
        "audio sink",
    )?;

    let thread_loop = unsafe { pw::thread_loop::ThreadLoopRc::new(Some("media-hub"), None) }
        .map_err(|e| to_pipewire_err(e, "create thread loop"))?;
    thread_loop.start();
    let play_underruns = Arc::new(AtomicU64::new(0));
    let walk = (|| -> Result<SessionObjects, PipeWireError> {
        let _guard = thread_loop.lock();
        let context = pw::context::ContextRc::new(&thread_loop, None)
            .map_err(|e| to_pipewire_err(e, "create context"))?;
        let core = context
            .connect_rc(None)
            .map_err(|e| to_pipewire_err(e, "connect core"))?;
        let mut streams: Vec<pw::stream::StreamRc> = Vec::new();
        let mut listeners: Vec<Box<dyn std::any::Any>> = Vec::new();

        // ---- Playback (stereo F32 48k -> default/specified sink) ----
        let mut play_props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            *pw::keys::MEDIA_ROLE => "Music",
            "node.name" => "media-hub-playback",
        };
        if let Some(target) = playback_target {
            play_props.insert(*pw::keys::TARGET_OBJECT, target.to_string());
        }
        let playback = pw::stream::StreamRc::new(core.clone(), "media-hub-playback", play_props)
            .map_err(|e| to_pipewire_err(e, "create playback stream"))?;
        let play_blocks = Arc::new(AtomicU64::new(0));
        let listener = playback
            .add_local_listener_with_user_data(PlaybackData {
                ring: endpoints.playback.clone(),
                channels: 2,
                underruns: play_underruns.clone(),
                blocks: play_blocks.clone(),
            })
            .param_changed(|_stream, data, id, param| {
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                let Some(param) = param else { return };
                if let Some(channels) = negotiated_channels(param) {
                    data.channels = channels.max(1);
                }
            })
            .process(|stream, data| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let datas = buffer.datas_mut();
                if datas.is_empty() {
                    return;
                }
                let info = &mut datas[0];
                let channels = data.channels as usize;
                let mut frames = 0usize;
                let mut underruns = 0usize;
                if let Some(slice) = info.data() {
                    // Fill at most one graph quantum (1024 frames = 21.3 ms)
                    // per callback. Filling the whole mapped buffer would
                    // make PipeWire play a long buffer (including silence)
                    // before asking for more, starving the ring/engine.
                    let frame_bytes = 4 * channels;
                    let max_frames = PLAYBACK_MAX_FRAMES.min(slice.len() / frame_bytes);
                    let end = max_frames * frame_bytes;
                    let (f, u) =
                        rt_fill_playback_interleaved(&mut slice[..end], channels, &data.ring);
                    frames = f;
                    underruns = u;
                }
                let chunk = info.chunk_mut();
                *chunk.offset_mut() = 0;
                *chunk.stride_mut() = (4 * channels) as _;
                *chunk.size_mut() = (frames * channels * 4) as _;
                data.blocks.fetch_add(1, Ordering::Relaxed);
                if underruns > 0 {
                    data.underruns
                        .fetch_add(underruns as u64, Ordering::Relaxed);
                }
            })
            .register()
            .map_err(|e| to_pipewire_err(e, "register playback listener"))?;
        listeners.push(Box::new(listener));
        let pod_bytes = audio_info_param(CANONICAL_SAMPLE_RATE, 2);
        let pod = Pod::from_bytes(&pod_bytes).ok_or_else(|| {
            PipeWireError::Stream("failed to build playback format pod".to_owned())
        })?;
        playback
            .connect(
                spa::utils::Direction::Output,
                playback_target,
                pw::stream::StreamFlags::AUTOCONNECT
                    | pw::stream::StreamFlags::MAP_BUFFERS
                    | pw::stream::StreamFlags::RT_PROCESS,
                &mut [pod],
            )
            .map_err(|e| to_pipewire_err(e, "connect playback stream"))?;
        streams.push(playback);

        // ---- Capture (mono F32 48k <- default/specified source) ----
        let mut cap_props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Music",
            "node.name" => "media-hub-capture",
        };
        if let Some(target) = capture_target {
            cap_props.insert(*pw::keys::TARGET_OBJECT, target.to_string());
        }
        let capture = pw::stream::StreamRc::new(core.clone(), "media-hub-capture", cap_props)
            .map_err(|e| to_pipewire_err(e, "create capture stream"))?;
        let listener = capture
            .add_local_listener_with_user_data(CaptureData {
                ring: endpoints.capture.clone(),
                channels: 1,
            })
            .param_changed(|_stream, data, id, param| {
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                let Some(param) = param else { return };
                if let Some(channels) = negotiated_channels(param) {
                    data.channels = channels.max(1);
                }
            })
            .process(|stream, data| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let datas = buffer.datas_mut();
                if datas.is_empty() {
                    return;
                }
                let info = &mut datas[0];
                let size = info.chunk().size() as usize;
                let channels = data.channels as usize;
                if let Some(slice) = info.data() {
                    let limit = size.min(slice.len());
                    rt_capture_interleaved(&slice[..limit], channels, &data.ring);
                }
            })
            .register()
            .map_err(|e| to_pipewire_err(e, "register capture listener"))?;
        listeners.push(Box::new(listener));
        let pod_bytes = audio_info_param(CANONICAL_SAMPLE_RATE, 1);
        let pod = Pod::from_bytes(&pod_bytes).ok_or_else(|| {
            PipeWireError::Stream("failed to build capture format pod".to_owned())
        })?;
        capture
            .connect(
                spa::utils::Direction::Input,
                capture_target,
                pw::stream::StreamFlags::AUTOCONNECT
                    | pw::stream::StreamFlags::MAP_BUFFERS
                    | pw::stream::StreamFlags::RT_PROCESS,
                &mut [pod],
            )
            .map_err(|e| to_pipewire_err(e, "connect capture stream"))?;
        streams.push(capture);

        // ---- Virtual content sink node (Audio/Sink) ----
        let content_sink_name = config.content_sink_name.clone();
        let content_props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Playback",
            *pw::keys::MEDIA_ROLE => "Music",
            *pw::keys::MEDIA_CLASS => "Audio/Sink",
            *pw::keys::NODE_NAME => content_sink_name.as_str(),
            *pw::keys::NODE_DESCRIPTION => "media-hub content sink",
            "node.autoconnect" => "false",
        };
        let content = pw::stream::StreamRc::new(core.clone(), &content_sink_name, content_props)
            .map_err(|e| to_pipewire_err(e, "create content sink stream"))?;
        let content_overflow = Arc::new(AtomicU64::new(0));
        let listener = content
            .add_local_listener_with_user_data(ContentData {
                ring: endpoints.content.clone(),
                channels: 2,
                overflow_frames: content_overflow.clone(),
            })
            .param_changed(|_stream, data, id, param| {
                if id != spa::param::ParamType::Format.as_raw() {
                    return;
                }
                let Some(param) = param else { return };
                if let Some(channels) = negotiated_channels(param) {
                    data.channels = channels.max(1);
                }
            })
            .process(|stream, data| {
                let Some(mut buffer) = stream.dequeue_buffer() else {
                    return;
                };
                let datas = buffer.datas_mut();
                if datas.is_empty() {
                    return;
                }
                let info = &mut datas[0];
                let size = info.chunk().size() as usize;
                let channels = data.channels as usize;
                let frame_bytes = 4 * channels.max(1);
                if let Some(slice) = info.data() {
                    let limit = size.min(slice.len());
                    let bytes = &slice[..limit];
                    let frames = bytes.len() / frame_bytes;
                    let pushed = rt_content_interleaved(bytes, channels, &data.ring);
                    if pushed < frames {
                        let _ = frames - pushed;
                        data.overflow_frames
                            .fetch_add((frames - pushed) as u64, Ordering::Relaxed);
                    }
                }
            })
            .register()
            .map_err(|e| to_pipewire_err(e, "register content listener"))?;
        listeners.push(Box::new(listener));
        let pod_bytes = audio_info_param(CANONICAL_SAMPLE_RATE, 2);
        let pod = Pod::from_bytes(&pod_bytes).ok_or_else(|| {
            PipeWireError::Stream("failed to build content format pod".to_owned())
        })?;
        content
            .connect(
                spa::utils::Direction::Input,
                None,
                pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
                &mut [pod],
            )
            .map_err(|e| to_pipewire_err(e, "connect content sink stream"))?;
        streams.push(content);

        Ok(SessionObjects {
            thread_loop: thread_loop.clone(),
            listeners,
            streams,
            core,
            context,
        })
    })();
    let objects = match walk {
        Ok(objects) => objects,
        Err(err) => {
            thread_loop.stop();
            return Err(err);
        }
    };

    let find_node = |kind: DeviceKind, default_name: &Option<String>| -> Option<String> {
        if let Some(name) = default_name {
            if let Some(d) = devices.iter().find(|d| d.kind == kind && d.name == *name) {
                return Some(d.name.clone());
            }
        }
        None
    };
    let default_sink_node = find_node(DeviceKind::Sink, &discovery.default_sink);
    let default_source_node = find_node(DeviceKind::Source, &discovery.default_source);
    let capture_name = capture_target
        .and_then(|id| {
            devices
                .iter()
                .find(|d| d.node_id == Some(id))
                .map(|d| d.name.clone())
        })
        .or_else(|| default_source_node.clone());
    let playback_name = playback_target
        .and_then(|id| {
            devices
                .iter()
                .find(|d| d.node_id == Some(id))
                .map(|d| d.name.clone())
        })
        .or_else(|| default_sink_node.clone());
    let detail = format!(
        "content sink '{}' exported; capture -> {}; playback -> {}",
        config.content_sink_name,
        capture_name.as_deref().unwrap_or("system default"),
        playback_name.as_deref().unwrap_or("system default"),
    );
    let info = PipeWireInfo {
        devices,
        default_source_node,
        default_sink_node,
        capture_target: capture_name,
        playback_target: playback_name,
        content_sink_exported: true,
        detail,
        playback_underruns: play_underruns.clone(),
    };
    Ok((info, objects))
}
