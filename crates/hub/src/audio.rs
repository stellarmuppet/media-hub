//! Audio plane composition for the hub: owns the deterministic [`AudioEngine`]
//! behind a mutex, and in PipeWire mode the session thread + engine tick
//! thread that bridge the engine with the real-time SPSC rings.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::Config;
use media_hub_audio::backend::{BackendInfo, DeviceDirectory};
use media_hub_audio::engine::{
    load_clip_stereo_48k, AudioEngine, AudioEngineConfig, ClipStatus, DuckRuleConfig,
    QUANTUM_SAMPLES,
};
use media_hub_audio::resample::Resampler;
use media_hub_audio::signal_gen::{measure_db, simulated_source_frames};
use media_hub_audio::wav::{write_wav_pcm16, WavData};
use media_hub_audio::{AudioError, MonitorStatus, StreamClass};
use media_hub_audio_pipewire::{PipeWireConfig, PipeWireEndpoints, PipeWireSession};

/// Startup snapshot exposed to status/doctor.
#[derive(Debug, Clone)]
pub struct AudioStartupInfo {
    pub requested_backend: String,
    pub backend: String,
    pub simulated: bool,
    pub detail: String,
    /// Set when the requested/auto backend could not start and we fell back
    /// to the simulated backend.
    pub fallback_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PlayOutcome {
    pub stream: String,
    pub file: String,
    pub frames: u64,
    pub duration_ms: u64,
    pub queued: bool,
    pub waited: bool,
    pub outcome: String,
}

#[derive(Debug, Clone)]
pub struct AppendOutcome {
    pub stream: String,
    pub file: String,
    pub frames: u64,
    pub duration_ms: u64,
    pub appended: bool,
}

#[derive(Debug, Clone)]
pub struct RecordOutcome {
    pub source: String,
    pub out: String,
    pub seconds: f64,
    pub frames: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub peak_db: f32,
    pub rms_db: f32,
    pub bytes: u64,
}

struct StreamPcmResampler {
    sample_rate: u32,
    channels: u16,
    resampler: Resampler,
}

pub struct AudioService {
    engine: Arc<Mutex<AudioEngine>>,
    append_resamplers: Mutex<HashMap<String, StreamPcmResampler>>,
    startup: AudioStartupInfo,
    simulated: bool,
    stop: Arc<AtomicBool>,
    engine_thread: Mutex<Option<JoinHandle<()>>>,
    session: Mutex<Option<PipeWireSession>>,
    sim_capture_pos: AtomicU64,
}

impl AudioService {
    /// Start the audio plane according to `config.audio.backend`.
    pub fn start(config: &Config, started_wall_ms: u64) -> Arc<Self> {
        let engine_config = engine_config_from(config);
        let requested = config.audio.backend.clone();
        if requested == "simulated" {
            let engine = build_engine(
                &engine_config,
                BackendInfo::simulated("configured simulated backend (no devices)"),
                DeviceDirectory::simulated(),
                false,
                started_wall_ms,
            );
            return Arc::new(Self::simulated(engine, &requested, None));
        }
        match try_start_pipewire(config, &engine_config, started_wall_ms) {
            Ok(pipes) => {
                let PipeWireStarted {
                    engine,
                    session,
                    engine_thread,
                    stop,
                    detail,
                } = pipes;
                let startup = AudioStartupInfo {
                    requested_backend: requested,
                    backend: "pipewire".to_owned(),
                    simulated: false,
                    detail,
                    fallback_error: None,
                };
                Arc::new(Self {
                    engine,
                    append_resamplers: Mutex::new(HashMap::new()),
                    startup,
                    simulated: false,
                    stop,
                    engine_thread: Mutex::new(Some(engine_thread)),
                    session: Mutex::new(Some(session)),
                    sim_capture_pos: AtomicU64::new(0),
                })
            }
            Err(err) => {
                tracing::warn!(%err, backend = %requested, "PipeWire backend unavailable; falling back to simulated audio");
                let detail = format!("simulated fallback ({requested} backend unavailable: {err})");
                let engine = build_engine(
                    &engine_config,
                    BackendInfo::simulated(detail.clone()),
                    DeviceDirectory::simulated(),
                    false,
                    started_wall_ms,
                );
                Arc::new(Self::simulated(engine, &requested, Some(err)))
            }
        }
    }

    fn simulated(engine: AudioEngine, requested: &str, fallback_error: Option<String>) -> Self {
        let detail = engine.backend_info().detail.clone();
        Self {
            engine: Arc::new(Mutex::new(engine)),
            append_resamplers: Mutex::new(HashMap::new()),
            startup: AudioStartupInfo {
                requested_backend: requested.to_owned(),
                backend: "simulated".to_owned(),
                simulated: true,
                detail,
                fallback_error,
            },
            simulated: true,
            stop: Arc::new(AtomicBool::new(false)),
            engine_thread: Mutex::new(None),
            session: Mutex::new(None),
            sim_capture_pos: AtomicU64::new(0),
        }
    }

    pub fn startup_info(&self) -> &AudioStartupInfo {
        &self.startup
    }

    pub fn is_simulated(&self) -> bool {
        self.simulated
    }

    fn lock_engine(&self) -> MutexGuard<'_, AudioEngine> {
        self.engine
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Run a closure against the engine under the engine mutex.
    pub fn with_engine<R>(
        &self,
        f: impl FnOnce(&mut AudioEngine) -> Result<R, AudioError>,
    ) -> Result<R, AudioError> {
        let mut engine = self.lock_engine();
        f(&mut engine)
    }

    /// Stop the engine/session threads (idempotent).
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.take_engine_thread() {
            let _ = join.join();
        }
        if let Some(session) = self.take_session() {
            session.shutdown();
        }
    }

    fn take_engine_thread(&self) -> Option<JoinHandle<()>> {
        self.engine_thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn take_session(&self) -> Option<PipeWireSession> {
        self.session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// Play a WAV file on `stream` (default `sfx.<file stem>`) and wait for
    /// it to finish (or be cancelled).
    pub fn play(
        &self,
        file: &str,
        stream: Option<&str>,
        class: Option<StreamClass>,
        urgent: bool,
    ) -> Result<PlayOutcome, AudioError> {
        let samples = load_clip_stereo_48k(Path::new(file))?;
        let frames = (samples.len() / 2) as u64;
        let stream_name = match stream {
            Some(name) if !name.trim().is_empty() => name.trim().to_owned(),
            _ => {
                let stem = Path::new(file)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("clip");
                let sanitized: String = stem
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                format!(
                    "sfx.{}",
                    if sanitized.is_empty() {
                        "clip"
                    } else {
                        &sanitized
                    }
                )
            }
        };
        let (clip_id, stream_ref, duration_ms, queued) = {
            let mut engine = self.lock_engine();
            let request = engine.play_samples(&stream_name, class, samples, urgent)?;
            (
                request.clip_id,
                request.stream,
                request.duration_ms,
                request.queued,
            )
        };
        let status = if self.simulated {
            let mut engine = self.lock_engine();
            let mut out = [0.0_f32; QUANTUM_SAMPLES];
            let mut guard = 10_000_000u32;
            loop {
                match engine.clip_status(clip_id) {
                    Some(s) if s.is_terminal() => {
                        engine.clear_clip_status(clip_id);
                        break s;
                    }
                    Some(_) => {
                        if guard == 0 {
                            return Err(AudioError::backend(
                                "clip did not finish in simulated rendering loop",
                            ));
                        }
                        guard -= 1;
                        engine.render_quantum_into(&mut out);
                    }
                    None => {
                        return Err(AudioError::backend("clip status disappeared"));
                    }
                }
            }
        } else {
            self.wait_for_clip(clip_id, duration_ms + 60_000)?
        };
        let outcome = match status {
            ClipStatus::Finished => "finished",
            ClipStatus::Cancelled => "cancelled",
            other => {
                return Err(AudioError::backend(format!(
                    "unexpected clip status {}",
                    other.as_str()
                )))
            }
        };
        Ok(PlayOutcome {
            stream: stream_ref,
            file: file.to_owned(),
            frames,
            duration_ms,
            queued,
            waited: true,
            outcome: outcome.to_owned(),
        })
    }

    fn wait_for_clip(&self, clip_id: u64, extra_ms: u64) -> Result<ClipStatus, AudioError> {
        let deadline = Instant::now() + Duration::from_millis(extra_ms);
        loop {
            {
                let mut engine = self.lock_engine();
                if let Some(status) = engine.clip_status(clip_id) {
                    if status.is_terminal() {
                        engine.clear_clip_status(clip_id);
                        return Ok(status);
                    }
                } else {
                    return Err(AudioError::backend("clip status disappeared"));
                }
            }
            if Instant::now() >= deadline {
                let mut engine = self.lock_engine();
                engine.clear_clip_status(clip_id);
                return Err(AudioError::backend("timed out waiting for clip playback"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Record mono 48 kHz WAV from a source or a tap ring snapshot.
    pub fn record(
        &self,
        source: &str,
        seconds: f64,
        out: &str,
    ) -> Result<RecordOutcome, AudioError> {
        if !seconds.is_finite() || seconds <= 0.0 || seconds > 120.0 {
            return Err(AudioError::invalid("record seconds must be > 0 and <= 120"));
        }
        let target_frames = ((seconds * 48_000.0).round() as usize).max(1);
        let source_trimmed = source.trim();
        let samples = if let Some(tap_name) = source_trimmed.strip_prefix("tap:") {
            let mut engine = self.lock_engine();
            let (mono, _channels) = engine.tap_record(tap_name, target_frames)?;
            if mono.is_empty() {
                return Err(AudioError::invalid(format!(
                    "tap '{tap_name}' has no retained frames yet"
                )));
            }
            mono
        } else {
            let record_id = {
                let mut engine = self.lock_engine();
                engine.validate_source(source_trimmed)?;
                engine.begin_record(target_frames)
            };
            if self.simulated {
                let start = self
                    .sim_capture_pos
                    .fetch_add(target_frames as u64, Ordering::Relaxed);
                let mut engine = self.lock_engine();
                let mut fed = 0usize;
                while fed < target_frames {
                    let chunk = (target_frames - fed).min(4800);
                    let frames = simulated_source_frames(start + fed as u64, chunk);
                    engine.feed_capture(&frames);
                    fed += chunk;
                }
                let data = engine.take_record(record_id);
                data.ok_or_else(|| {
                    AudioError::backend("simulated capture did not complete the record request")
                })?
            } else {
                self.wait_for_record(record_id, seconds)?
            }
        };
        let frames = samples.len() as u64;
        let (rms_db, peak_db) = measure_db(&samples);
        let wav = WavData {
            sample_rate: media_hub_audio::CANONICAL_SAMPLE_RATE,
            channels: 1,
            samples,
        };
        let bytes = write_wav_pcm16(Path::new(out), &wav)
            .map_err(|err| AudioError::io(format!("failed to write {out}: {err}")))?;
        Ok(RecordOutcome {
            source: source_trimmed.to_owned(),
            out: out.to_owned(),
            seconds,
            frames,
            sample_rate: media_hub_audio::CANONICAL_SAMPLE_RATE,
            channels: 1,
            peak_db,
            rms_db,
            bytes,
        })
    }

    fn wait_for_record(&self, record_id: u64, seconds: f64) -> Result<Vec<f32>, AudioError> {
        let deadline = Instant::now() + Duration::from_secs_f64(seconds + 5.0);
        loop {
            {
                let mut engine = self.lock_engine();
                if let Some(data) = engine.take_record(record_id) {
                    return Ok(data);
                }
            }
            if Instant::now() >= deadline {
                let mut engine = self.lock_engine();
                engine.cancel_record(record_id);
                return Err(AudioError::backend(
                    "timed out waiting for capture from PipeWire",
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Start a variable-length push-to-talk capture (capped at 30 s).
    pub fn ptt_start(&self) -> Result<u64, AudioError> {
        const MAX_PTT_SECONDS: f64 = 30.0;
        let target_frames = (MAX_PTT_SECONDS * 48_000.0) as usize;
        let id = {
            let mut engine = self.lock_engine();
            engine.begin_record(target_frames)
        };
        if self.simulated {
            // Keep simulated tests useful: feed one second of deterministic
            // capture audio that `ptt_stop` returns.
            let start = self.sim_capture_pos.fetch_add(48_000, Ordering::Relaxed);
            let frames = simulated_source_frames(start, 48_000);
            let mut engine = self.lock_engine();
            engine.feed_capture(&frames);
        }
        Ok(id)
    }

    /// Stop a push-to-talk capture, write mono 48 kHz WAV, return stats.
    pub fn ptt_stop(&self, id: u64, out: &str) -> Result<RecordOutcome, AudioError> {
        let samples = {
            let mut engine = self.lock_engine();
            engine.finish_record(id).ok_or_else(|| {
                AudioError::not_found(format!("no active push-to-talk capture {id}"))
            })?
        };
        let frames = samples.len() as u64;
        let (rms_db, peak_db) = measure_db(&samples);
        let wav = WavData {
            sample_rate: media_hub_audio::CANONICAL_SAMPLE_RATE,
            channels: 1,
            samples,
        };
        let bytes = write_wav_pcm16(Path::new(out), &wav)
            .map_err(|err| AudioError::io(format!("failed to write {out}: {err}")))?;
        let sample_rate = media_hub_audio::CANONICAL_SAMPLE_RATE;
        let seconds = frames as f64 / sample_rate as f64;
        Ok(RecordOutcome {
            source: "ptt".to_owned(),
            out: out.to_owned(),
            seconds,
            frames,
            sample_rate,
            channels: 1,
            peak_db,
            rms_db,
            bytes,
        })
    }

    /// Discard an in-progress push-to-talk capture.
    pub fn ptt_cancel(&self, id: u64) -> bool {
        let mut engine = self.lock_engine();
        engine.finish_record(id).is_some()
    }

    /// Append WAV audio to the active `stream` clip (or start one). Audio is
    /// resampled to the canonical 48 kHz stereo mix; used for streamed TTS.
    pub fn append(
        &self,
        file: &str,
        stream: Option<&str>,
        class: Option<StreamClass>,
    ) -> Result<AppendOutcome, AudioError> {
        let samples = load_clip_stereo_48k(Path::new(file))?;
        let frames = (samples.len() / 2) as u64;
        let stream_name = match stream {
            Some(name) if !name.trim().is_empty() => name.trim().to_owned(),
            _ => "tts.response".to_owned(),
        };
        let (stream_ref, duration_ms, appended) = {
            let mut engine = self.lock_engine();
            let (request, appended) =
                engine.append_or_play_samples(&stream_name, class, samples, false)?;
            (request.stream, request.duration_ms, appended)
        };
        Ok(AppendOutcome {
            stream: stream_ref,
            file: file.to_owned(),
            frames,
            duration_ms,
            appended,
        })
    }

    /// Append raw little-endian PCM16 audio to `stream` using a persistent
    /// streaming resampler (state carried across chunks for gapless audio).
    pub fn append_pcm(
        &self,
        file: &str,
        stream: Option<&str>,
        class: Option<StreamClass>,
        sample_rate: u32,
        channels: u16,
    ) -> Result<AppendOutcome, AudioError> {
        if sample_rate == 0 || channels == 0 || channels > 8 {
            return Err(AudioError::invalid(
                "append_pcm: invalid sample_rate/channels",
            ));
        }
        let raw = std::fs::read(file)
            .map_err(|err| AudioError::io(format!("cannot read {file}: {err}")))?;
        let frame_bytes = 2 * channels as usize;
        if raw.is_empty() || raw.len() % frame_bytes != 0 {
            return Err(AudioError::invalid(format!(
                "append_pcm: {file} is not aligned PCM16 for {channels} channel(s)"
            )));
        }
        let mut samples = Vec::with_capacity(raw.len() / 2);
        for pair in raw.as_chunks::<2>().0 {
            samples.push(i16::from_le_bytes(*pair) as f32 / 32768.0);
        }
        let stream_name = match stream {
            Some(name) if !name.trim().is_empty() => name.trim().to_owned(),
            _ => "tts.response".to_owned(),
        };
        let bare = stream_name
            .strip_prefix("stream:")
            .unwrap_or(&stream_name)
            .to_owned();
        let stream_ref = format!("stream:{bare}");
        let active = {
            let engine = self.lock_engine();
            engine.stream_has_active_clip(&stream_name)
        };
        let mut resampled = Vec::new();
        {
            let mut resamplers = self
                .append_resamplers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !active {
                resamplers.remove(&stream_ref);
            }
            let state =
                resamplers
                    .entry(stream_ref.clone())
                    .or_insert_with(|| StreamPcmResampler {
                        sample_rate,
                        channels,
                        resampler: Resampler::new(sample_rate, 48_000, channels),
                    });
            if state.sample_rate != sample_rate || state.channels != channels {
                state.sample_rate = sample_rate;
                state.channels = channels;
                state.resampler = Resampler::new(sample_rate, 48_000, channels);
            }
            state.resampler.process(&samples, &mut resampled);
        }
        let mut stereo = Vec::new();
        if channels == 1 {
            stereo.reserve(resampled.len() * 2);
            for sample in resampled {
                stereo.push(sample);
                stereo.push(sample);
            }
        } else if channels == 2 {
            stereo = resampled;
        } else {
            let channel_count = channels as usize;
            for frame in resampled.chunks_exact(channel_count) {
                stereo.push(frame[0]);
                stereo.push(frame[1]);
            }
        }
        if stereo.is_empty() {
            return Ok(AppendOutcome {
                stream: stream_ref,
                file: file.to_owned(),
                frames: 0,
                duration_ms: 0,
                appended: active,
            });
        }
        let (request, appended) = {
            let mut engine = self.lock_engine();
            engine.append_or_play_samples(&stream_name, class, stereo, false)?
        };
        Ok(AppendOutcome {
            stream: request.stream,
            file: file.to_owned(),
            frames: request.frames,
            duration_ms: request.duration_ms,
            appended,
        })
    }

    /// Cancel active blocking clips (and queued clips) for a stream (or all).
    pub fn cancel(&self, stream: Option<&str>) -> u32 {
        let cancelled = {
            let mut engine = self.lock_engine();
            engine.cancel_stream(stream)
        };
        let mut resamplers = self
            .append_resamplers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match stream {
            Some(raw) => {
                let bare = raw.trim().strip_prefix("stream:").unwrap_or(raw.trim());
                resamplers.remove(&format!("stream:{bare}"));
            }
            None => resamplers.clear(),
        }
        cancelled
    }

    pub fn monitor_start(&self, source: Option<&str>) -> Result<MonitorStatus, AudioError> {
        let source = source.unwrap_or("local.default");
        let mut engine = self.lock_engine();
        engine.monitor_start(source)?;
        if self.simulated {
            let feed = simulated_source_frames(0, 4_800);
            engine.feed_capture(&feed);
        }
        Ok(engine.monitor_status())
    }

    pub fn monitor_stop(&self) -> Result<MonitorStatus, AudioError> {
        let mut engine = self.lock_engine();
        engine.monitor_stop()
    }
}

impl Drop for AudioService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn engine_config_from(config: &Config) -> AudioEngineConfig {
    let mut duck_rules = Vec::new();
    for rule in &config.audio.duck_rules {
        let when = StreamClass::parse(&rule.when).unwrap_or(StreamClass::Response);
        duck_rules.push(DuckRuleConfig {
            id: rule.id.clone(),
            when,
            target: rule.target.clone(),
            db: rule.db as f32,
            attack_ms: rule.attack_ms as u32,
            release_ms: rule.release_ms as u32,
        });
    }
    AudioEngineConfig {
        content_sink_name: config.audio.content_sink.clone(),
        pre_roll_ms: config.activation.pre_roll_ms as u32,
        duck_rules,
    }
}

fn build_engine(
    engine_config: &AudioEngineConfig,
    backend: BackendInfo,
    devices: DeviceDirectory,
    content_exported: bool,
    started_wall_ms: u64,
) -> AudioEngine {
    match AudioEngine::new(
        engine_config.clone(),
        backend.clone(),
        devices.clone(),
        content_exported,
        started_wall_ms,
    ) {
        Ok(engine) => engine,
        Err(err) => {
            tracing::error!(%err, "audio engine rejected configured duck rules; starting without them");
            AudioEngine::new(
                AudioEngineConfig {
                    duck_rules: Vec::new(),
                    ..engine_config.clone()
                },
                backend,
                devices,
                content_exported,
                started_wall_ms,
            )
            .expect("audio engine with default graph must initialize")
        }
    }
}

struct PipeWireStarted {
    engine: Arc<Mutex<AudioEngine>>,
    session: PipeWireSession,
    engine_thread: JoinHandle<()>,
    stop: Arc<AtomicBool>,
    detail: String,
}

fn try_start_pipewire(
    config: &Config,
    engine_config: &AudioEngineConfig,
    started_wall_ms: u64,
) -> Result<PipeWireStarted, String> {
    let endpoints = PipeWireEndpoints::new();
    let pw_config = PipeWireConfig {
        content_sink_name: config.audio.content_sink.clone(),
        default_source: config.audio.default_source.clone(),
        default_sink: config.audio.default_sink.clone(),
    };
    let session =
        PipeWireSession::start(pw_config, endpoints.clone()).map_err(|err| err.to_string())?;
    let info = session.info.clone();
    let devices = DeviceDirectory::from_devices(&info.devices);
    let backend = BackendInfo::pipewire(info.detail.clone());
    let engine = match AudioEngine::new(
        engine_config.clone(),
        backend,
        devices,
        info.content_sink_exported,
        started_wall_ms,
    ) {
        Ok(engine) => engine,
        Err(err) => {
            session.shutdown();
            return Err(err.to_string());
        }
    };
    let mut engine = engine;
    engine.set_playback_underruns(info.playback_underruns.clone());
    let engine = Arc::new(Mutex::new(engine));
    let stop = Arc::new(AtomicBool::new(false));
    let thread_engine = engine.clone();
    let thread_endpoints = endpoints;
    let thread_stop = stop.clone();
    let engine_thread = match std::thread::Builder::new()
        .name("media-hub-audio".to_owned())
        .spawn(move || {
            engine_tick_loop(thread_engine, thread_endpoints, thread_stop);
        }) {
        Ok(handle) => handle,
        Err(err) => {
            session.shutdown();
            return Err(format!("failed to spawn audio engine thread: {err}"));
        }
    };
    let detail = info.detail.clone();
    Ok(PipeWireStarted {
        engine,
        session,
        engine_thread,
        stop,
        detail,
    })
}

/// 10 ms engine tick: drain capture/content rings, render one quantum, push
/// to the playback ring (only when the ring has room, so the timeline never
/// silently drops audio).
fn engine_tick_loop(
    engine: Arc<Mutex<AudioEngine>>,
    endpoints: PipeWireEndpoints,
    stop: Arc<AtomicBool>,
) {
    let mut capture_scratch = Vec::with_capacity(4096);
    let mut content_scratch = Vec::with_capacity(4096);
    let mut out = [0.0_f32; QUANTUM_SAMPLES];
    let quantum = Duration::from_millis(10);
    // Keep ~4 engine quanta (40 ms) buffered in the playback ring so PipeWire's
    // 1024-frame (21.3 ms) graph-quantum callbacks never underrun when aligned
    // against our 10 ms ticks. Cap top-ups per tick to keep the tick bounded.
    let target_samples = QUANTUM_SAMPLES * 4;
    let max_topup_quanta = 8usize;
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        {
            let mut guard = engine
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.drain_capture_ring(&endpoints.capture, &mut capture_scratch);
            guard.drain_content_ring(&endpoints.content, &mut content_scratch);
            let mut budget = max_topup_quanta;
            while budget > 0
                && endpoints.playback.len() < target_samples
                && endpoints.playback.available() >= QUANTUM_SAMPLES
            {
                guard.render_quantum_into(&mut out);
                let pushed = endpoints.playback.push_slice(&out);
                if pushed != QUANTUM_SAMPLES {
                    tracing::warn!(pushed, "short playback ring push");
                }
                budget -= 1;
            }
        }
        next += quantum;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else if now.duration_since(next) > Duration::from_millis(100) {
            // Fell far behind (e.g. suspended); resync instead of bursting.
            next = now;
        }
    }
}
