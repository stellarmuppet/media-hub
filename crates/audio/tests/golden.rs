//! Golden tests for the audio plane: mixer, fade/duck envelopes,
//! arbitration, taps/pre-roll, monitor, content sink, and graph mutations.
//! No PipeWire, GPU, or devices: the simulated backend + deterministic engine
//! drive everything offline.

use media_hub_audio::backend::{BackendInfo, DeviceDirectory};
use media_hub_audio::engine::{
    AudioEngine, AudioEngineConfig, ClipStatus, DuckRuleConfig, PlayRequest, QUANTUM_SAMPLES,
};
use media_hub_audio::envelope::db_to_amp;
use media_hub_audio::signal_gen::simulated_source_frames;
use media_hub_audio::StreamClass;
use media_hub_protocol::audio::*;

const Q: usize = 480;

fn engine_with_duck(duck_rules: Vec<DuckRuleConfig>) -> AudioEngine {
    AudioEngine::new(
        AudioEngineConfig {
            content_sink_name: "media_hub.content".into(),
            pre_roll_ms: 400,
            duck_rules,
        },
        BackendInfo::simulated("test"),
        DeviceDirectory::simulated(),
        false,
        1_000,
    )
    .unwrap()
}

fn default_duck_engine() -> AudioEngine {
    engine_with_duck(vec![
        DuckRuleConfig {
            id: Some("duck.response-content".into()),
            when: StreamClass::Response,
            target: "content".into(),
            db: -12.0,
            attack_ms: 150,
            release_ms: 400,
        },
        DuckRuleConfig {
            id: Some("duck.sfx-content".into()),
            when: StreamClass::Sfx,
            target: "content".into(),
            db: -6.0,
            attack_ms: 150,
            release_ms: 400,
        },
    ])
}

fn render(engine: &mut AudioEngine, quanta: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(quanta * QUANTUM_SAMPLES);
    for _ in 0..quanta {
        let mut buf = [0.0_f32; QUANTUM_SAMPLES];
        engine.render_quantum_into(&mut buf);
        out.extend_from_slice(&buf);
    }
    out
}

fn const_stereo(amplitude: f32, frames: usize) -> Vec<f32> {
    vec![amplitude; frames * 2]
}

fn mono(samples: &[f32]) -> Vec<f32> {
    samples.iter().step_by(2).copied().collect()
}

fn rms_db(samples: &[f32]) -> f32 {
    let (rms, _) = media_hub_audio::signal_gen::measure_db(samples);
    rms
}

fn tap_frames(engine: &mut AudioEngine, tap: &str, frames: usize) -> Vec<f32> {
    let (mono, _channels) = engine.tap_record(&format!("tap:{tap}"), frames).unwrap();
    mono
}

fn play(
    engine: &mut AudioEngine,
    stream: &str,
    class: Option<StreamClass>,
    amplitude: f32,
    frames: usize,
) -> PlayRequest {
    engine
        .play_samples(stream, class, const_stereo(amplitude, frames), false)
        .unwrap()
}

#[test]
fn mixer_sums_stream_classes_into_master() {
    let mut engine = engine_with_duck(vec![]);
    let sfx = play(&mut engine, "sfx.chime", None, 0.1, 48_000);
    let response = play(&mut engine, "tts.response", None, 0.2, 48_000);
    assert_eq!(sfx.stream, "stream:sfx.chime");
    assert_eq!(response.stream, "stream:tts.response");
    assert!(!sfx.queued && !response.queued);
    assert_eq!(sfx.duration_ms, 1_000);

    let out = render(&mut engine, 2);
    // Both streams auto-linked to bus:interaction -> bus:master -> sink:local.default.
    for frame in out.as_chunks::<2>().0 {
        assert!((frame[0] - 0.3).abs() < 1e-6, "{}", frame[0]);
        assert!((frame[1] - 0.3).abs() < 1e-6, "{}", frame[1]);
    }
    // Timeline advanced exactly 2 quanta.
    assert_eq!(engine.timeline_frame(), 2 * Q as u64);
    let status = engine.status_result();
    assert_eq!(status.timeline.ts_mono_ms, 20);
    assert_eq!(status.counters.quanta_rendered, 2);
    assert_eq!(status.format.sample_rate, 48_000);
    assert_eq!(status.format.quantum_frames, 480);
}

#[test]
fn stream_gain_mute_ramps_and_delta_golden() {
    let mut engine = engine_with_duck(vec![]);
    play(&mut engine, "sfx.chime", None, 0.5, 240_000);
    engine
        .tap_add("stream:sfx.chime", "sfx.tap", Some(5_000))
        .unwrap();

    render(&mut engine, 5);
    let before = tap_frames(&mut engine, "sfx.tap", Q);
    assert!(before.iter().all(|&s| (s - 0.5).abs() < 1e-6));

    // -6 dB with a 20 ms (960-sample) attack ramp.
    let gain = engine.gain("sfx.chime", -6.0, false).unwrap();
    assert_eq!(gain.gain_db, -6.0);
    assert_eq!(gain.target, "stream:sfx.chime");
    render(&mut engine, 20);
    let settled = tap_frames(&mut engine, "sfx.tap", Q);
    let expected = 0.5 * db_to_amp(-6.0);
    assert!(
        settled.iter().all(|&s| (s - expected).abs() < 1e-4),
        "expected {expected}, got {:?}",
        &settled[..4]
    );

    // Delta -3 dB -> -9 dB.
    let gain = engine.gain("sfx.chime", -3.0, true).unwrap();
    assert_eq!(gain.gain_db, -9.0);
    render(&mut engine, 20);
    let settled = tap_frames(&mut engine, "sfx.tap", Q);
    let expected = 0.5 * db_to_amp(-9.0);
    assert!(settled.iter().all(|&s| (s - expected).abs() < 1e-4));

    // Mute -> silences over the 20 ms ramp, unmute restores.
    engine.mute("sfx.chime", true).unwrap();
    render(&mut engine, 20);
    let muted = tap_frames(&mut engine, "sfx.tap", Q);
    assert!(muted.iter().all(|&s| s.abs() < 1e-5), "muted {muted:?}");
    engine.mute("sfx.chime", false).unwrap();
    render(&mut engine, 21);
    let restored = tap_frames(&mut engine, "sfx.tap", Q);
    assert!(restored.iter().all(|&s| (s - expected).abs() < 1e-4));

    // Bus gain/mute also work (target by bare bus name).
    let gain = engine.gain("interaction", -3.0, false).unwrap();
    assert_eq!(gain.target, "bus:interaction");
    assert_eq!(gain.gain_db, -3.0);
    engine.mute("master", true).unwrap();
    render(&mut engine, 20);
    let muted = render(&mut engine, 1);
    assert!(muted.iter().all(|&s| s.abs() < 1e-5));

    // Invalid gain values and unknown targets are rejected.
    assert!(engine.gain("sfx.chime", 100.0, false).is_err());
    assert!(engine.gain("sfx.chime", f32::NAN, false).is_err());
    assert!(engine.gain("no.such.stream", 0.0, false).is_err());
}

#[test]
fn duck_attack_150ms_hold_release_400ms_golden() {
    let mut engine = default_duck_engine();
    // Content stream constant 0.5 for 5 s; response constant 0.25 for 1 s.
    play(&mut engine, "content.music", None, 0.5, 240_000);
    engine
        .tap_add("bus:content", "content.tap", Some(10_000))
        .unwrap();

    // 1 s of content before the response: no ducking (0 dB).
    render(&mut engine, 100);
    let pre = tap_frames(&mut engine, "content.tap", Q);
    assert!(
        pre.iter().all(|&s| (s - 0.5).abs() < 1e-6),
        "{:?}",
        &pre[..4]
    );

    // Start response: duck -12 dB, attack 150 ms = 15 quanta.
    let response = play(
        &mut engine,
        "tts.response",
        Some(StreamClass::Response),
        0.25,
        48_000,
    );
    assert!(!response.queued);

    // First quantum of the 150 ms ramp: average attenuation ~0.40 dB.
    render(&mut engine, 1);
    let first = tap_frames(&mut engine, "content.tap", Q);
    let first_rms = rms_db(&first);
    let expected_first_rms = 20.0 * (0.5_f32).log10() - 0.4008;
    assert!(
        (first_rms - expected_first_rms).abs() < 0.08,
        "first quantum rms {first_rms}, expected ~{expected_first_rms}"
    );

    // Complete the 150 ms attack (14 more quanta) and one held quantum.
    render(&mut engine, 15);
    let steady = tap_frames(&mut engine, "content.tap", Q);
    let expected = 0.5 * db_to_amp(-12.0);
    assert!(
        steady.iter().all(|&s| (s - expected).abs() < 1e-4),
        "steady {expected}, got {:?}",
        &steady[..4]
    );
    let rule = engine
        .duck_list()
        .rules
        .into_iter()
        .find(|r| r.id == "duck.response-content")
        .unwrap();
    assert!(rule.active);
    assert!((rule.current_db - -12.0).abs() < 1e-3);
    let content = engine.content_status();
    assert!((content.duck_db - -12.0).abs() < 1e-3);

    // The response has played 16 quanta; render the remaining 84 (100 total).
    render(&mut engine, 84);
    assert_eq!(
        engine.clip_status(response.clip_id),
        Some(ClipStatus::Finished)
    );
    // Release: 400 ms = 40 quanta; the 20th quantum ends exactly at -6 dB.
    render(&mut engine, 20);
    let mid = tap_frames(&mut engine, "content.tap", Q);
    let expected_mid = 0.5 * db_to_amp(-6.0);
    let last = *mid.last().unwrap();
    assert!(
        (last - expected_mid).abs() < 1e-3,
        "release mid last sample {last}, expected {expected_mid}"
    );
    assert!(
        mid.windows(2).all(|w| w[1] >= w[0] - 1e-7),
        "release is monotonic"
    );
    let rule = engine
        .duck_list()
        .rules
        .into_iter()
        .find(|r| r.id == "duck.response-content")
        .unwrap();
    assert!(!rule.active);
    assert!((rule.current_db - -6.0).abs() < 0.05, "{}", rule.current_db);
    render(&mut engine, 21);
    let restored = tap_frames(&mut engine, "content.tap", Q);
    assert!(restored.iter().all(|&s| (s - 0.5).abs() < 1e-5));
}

#[test]
fn sfx_ducks_content_six_db_golden() {
    let mut engine = default_duck_engine();
    play(&mut engine, "content.music", None, 0.5, 480_000);
    engine
        .tap_add("bus:content", "content.tap", Some(10_000))
        .unwrap();
    render(&mut engine, 5);
    play(&mut engine, "sfx.chime", None, 0.1, 48_000);
    render(&mut engine, 16); // 150 ms attack + 1 quantum hold
    let steady = tap_frames(&mut engine, "content.tap", Q);
    let expected = 0.5 * db_to_amp(-6.0);
    assert!(
        steady.iter().all(|&s| (s - expected).abs() < 1e-4),
        "{expected} vs {:?}",
        &steady[..4]
    );
}

#[test]
fn announcements_queue_behind_response_and_urgent_preempts_with_50ms_fade() {
    let mut engine = engine_with_duck(vec![]);
    let response = play(&mut engine, "tts.response", None, 0.2, 96_000); // 2 s
    engine
        .tap_add("stream:tts.response", "resp.tap", Some(5_000))
        .unwrap();
    render(&mut engine, 10); // 100 ms of response playing
    let normal_ann = engine
        .play_samples(
            "announcement.job",
            Some(StreamClass::Announcement),
            const_stereo(0.05, 48_000),
            false,
        )
        .unwrap();
    assert!(normal_ann.queued);
    assert_eq!(
        engine.clip_status(normal_ann.clip_id),
        Some(ClipStatus::Queued)
    );

    // While queued, the announcement contributes nothing to the output.
    let out = render(&mut engine, 2);
    assert!(
        out.iter().all(|&s| (s - 0.2).abs() < 1e-6),
        "{:?}",
        &out[..4]
    );
    assert_eq!(
        engine.clip_status(normal_ann.clip_id),
        Some(ClipStatus::Queued)
    );

    // Urgent announcement preempts: starts now; response fades over 50 ms.
    let urgent = engine
        .play_samples(
            "announcement.urgent",
            Some(StreamClass::Announcement),
            const_stereo(0.05, 48_000),
            true,
        )
        .unwrap();
    assert!(!urgent.queued);
    assert_eq!(engine.clip_status(urgent.clip_id), Some(ClipStatus::Active));

    // Render the 5-quantum (50 ms) fade. The response fades linearly to zero
    // with bounded per-sample steps (no click), urgent announcement mixes in.
    let fade = render(&mut engine, 5);
    let resp_tap = tap_frames(&mut engine, "resp.tap", 2400);
    assert!((resp_tap[0] - 0.2).abs() < 1e-5, "first {}", resp_tap[0]);
    assert!(resp_tap[2399].abs() < 1e-4, "last {}", resp_tap[2399]);
    let mut max_step = 0.0_f32;
    for w in resp_tap.windows(2) {
        max_step = max_step.max((w[1] - w[0]).abs());
    }
    assert!(
        max_step < 2e-4,
        "fade per-sample step {max_step} (click risk)"
    );
    // Urgent announcement is audible in the master output during the fade.
    assert!(mono(&fade).iter().any(|&s| s > 0.2));

    assert_eq!(
        engine.clip_status(response.clip_id),
        Some(ClipStatus::Cancelled)
    );
    // Response stream tap is silent after the fade.
    render(&mut engine, 1);
    let after = tap_frames(&mut engine, "resp.tap", Q);
    assert!(after.last().unwrap().abs() < 1e-4);

    // Finish the urgent announcement (100 quanta total; 6 rendered).
    render(&mut engine, 94);
    assert_eq!(
        engine.clip_status(urgent.clip_id),
        Some(ClipStatus::Finished)
    );
    // Next quantum: queued normal announcement automatically starts.
    render(&mut engine, 1);
    assert_eq!(
        engine.clip_status(normal_ann.clip_id),
        Some(ClipStatus::Active)
    );
    render(&mut engine, 100);
    assert_eq!(
        engine.clip_status(normal_ann.clip_id),
        Some(ClipStatus::Finished)
    );
}

#[test]
fn responses_sequence_one_at_a_time() {
    let mut engine = engine_with_duck(vec![]);
    let first = play(
        &mut engine,
        "tts.response.1",
        Some(StreamClass::Response),
        0.1,
        4_800,
    );
    let second = play(
        &mut engine,
        "tts.response.2",
        Some(StreamClass::Response),
        0.2,
        4_800,
    );
    assert!(!first.queued);
    assert!(second.queued);
    assert_eq!(engine.clip_status(second.clip_id), Some(ClipStatus::Queued));

    // 10-quantum first phrase.
    render(&mut engine, 10);
    assert_eq!(
        engine.clip_status(first.clip_id),
        Some(ClipStatus::Finished)
    );
    render(&mut engine, 1);
    assert_eq!(engine.clip_status(second.clip_id), Some(ClipStatus::Active));
    render(&mut engine, 10);
    assert_eq!(
        engine.clip_status(second.clip_id),
        Some(ClipStatus::Finished)
    );

    // Same stream while active conflicts.
    let a = play(&mut engine, "tts.response.3", None, 0.1, 4_800);
    assert!(!a.queued);
    let err = engine
        .play_samples("tts.response.3", None, const_stereo(0.1, 480), false)
        .unwrap_err();
    assert!(
        matches!(err, media_hub_audio::AudioError::Conflict(_)),
        "{err}"
    );
}

#[test]
fn graph_mutations_validate_and_track() {
    let mut engine = default_duck_engine();
    let graph = engine.graph_snapshot();
    assert_eq!(graph.buses.len(), 3);
    assert!(graph.links.contains(&LinkInfo {
        from: "bus:master".into(),
        to: "sink:local.default".into()
    }));
    assert_eq!(graph.duck_rules.len(), 2);
    assert_eq!(graph.duck_rules[0].target, "bus:content");
    assert_eq!(graph.content_sink, "media_hub.content");
    assert!(!graph.content_exported);

    // Link validation.
    play(&mut engine, "sfx.chime", None, 0.1, 480);
    let err = engine
        .link("stream:sfx.chime", "stream:sfx.chime")
        .unwrap_err();
    assert!(matches!(err, media_hub_audio::AudioError::InvalidParams(_)));
    // Cycle: content -> master exists, so master -> content is rejected.
    let err = engine.link("bus:master", "bus:content").unwrap_err();
    assert!(
        matches!(err, media_hub_audio::AudioError::InvalidParams(_)),
        "{err}"
    );
    // Duplicate link.
    let err = engine
        .link("stream:sfx.chime", "bus:interaction")
        .unwrap_err();
    assert!(
        matches!(err, media_hub_audio::AudioError::Conflict(_)),
        "{err}"
    );
    // Reroute: unlink interaction, link to master directly.
    engine
        .unlink("stream:sfx.chime", "bus:interaction")
        .unwrap();
    engine.link("stream:sfx.chime", "bus:master").unwrap();
    engine.unlink("stream:sfx.chime", "bus:master").unwrap();
    let err = engine.unlink("stream:sfx.chime", "bus:master").unwrap_err();
    assert!(matches!(err, media_hub_audio::AudioError::NotFound(_)));
    let err = engine.link("no.such.node", "bus:master").unwrap_err();
    assert!(matches!(err, media_hub_audio::AudioError::NotFound(_)));
    let err = engine.link("sink:local.default", "bus:master").unwrap_err();
    assert!(matches!(err, media_hub_audio::AudioError::InvalidParams(_)));

    // Duck rules: add/remove/validation.
    let added = engine
        .duck_add(&DuckAddParams {
            id: None,
            when: "response".into(),
            target: "bus:content".into(),
            db: -9.0,
            attack_ms: Some(100),
            release_ms: Some(300),
        })
        .unwrap();
    assert_eq!(added.id, "duck-1");
    assert_eq!(added.target, "bus:content");
    assert!(matches!(
        engine.duck_add(&DuckAddParams {
            id: Some("duck-1".into()),
            when: "response".into(),
            target: "content".into(),
            db: -6.0,
            attack_ms: None,
            release_ms: None,
        }),
        Err(media_hub_audio::AudioError::Conflict(_))
    ));
    assert!(matches!(
        engine.duck_add(&DuckAddParams {
            id: None,
            when: "response".into(),
            target: "content".into(),
            db: 3.0,
            attack_ms: None,
            release_ms: None,
        }),
        Err(media_hub_audio::AudioError::InvalidParams(_))
    ));
    assert!(matches!(
        engine.duck_add(&DuckAddParams {
            id: None,
            when: "bogus".into(),
            target: "content".into(),
            db: -3.0,
            attack_ms: None,
            release_ms: None,
        }),
        Err(media_hub_audio::AudioError::InvalidParams(_))
    ));
    assert_eq!(engine.duck_list().rules.len(), 3);
    engine
        .duck_remove(&DuckRemoveParams {
            id: "duck-1".into(),
        })
        .unwrap();
    assert_eq!(engine.duck_list().rules.len(), 2);
    assert!(matches!(
        engine.duck_remove(&DuckRemoveParams {
            id: "duck-1".into()
        }),
        Err(media_hub_audio::AudioError::NotFound(_))
    ));

    // Taps add/remove and validation.
    play(&mut engine, "content.music", None, 0.1, 480);
    let tap = engine
        .tap_add("content.music", "content.tap", Some(1_000))
        .unwrap();
    assert_eq!(tap.target, "stream:content.music");
    assert_eq!(tap.ring_ms, 1_000);
    assert_eq!(tap.channels, 2);
    assert_eq!(tap.retained_frames, 0);
    let bus_tap = engine.tap_add("bus:content", "bus.tap", None).unwrap();
    assert_eq!(bus_tap.channels, 2);
    assert_eq!(bus_tap.ring_ms, 10_000);
    assert!(engine.tap_add("bus:content", "bus.tap", None).is_err());
    assert!(engine.tap_add("sink:local.default", "x", None).is_err());
    assert!(engine.tap_add("bus:content", "bad name", None).is_err());
    engine.tap_remove("content.tap").unwrap();
    assert!(engine.tap_remove("content.tap").is_err());
}

#[test]
fn tap_pre_roll_monitor_and_record_requests() {
    let mut engine = engine_with_duck(vec![]);
    engine
        .tap_add("local.default", "mic.tap", Some(1_000))
        .unwrap();
    let started = engine.monitor_start("local.default").unwrap();
    assert!(started.active);
    assert_eq!(started.source.as_deref(), Some("source:local.default"));

    // Feed 1 s of the deterministic simulated source as capture.
    let feed = simulated_source_frames(0, 48_000);
    engine.feed_capture(&feed);
    let monitor = engine.monitor_status();
    assert_eq!(monitor.frames, 48_000);
    assert_eq!(monitor.quanta, 100);
    assert_eq!(monitor.active_quanta, 100);
    // Peak ~ -18.06 dBFS, RMS ~ peak - 3.01 dB.
    assert!(
        (monitor.peak_db - -18.06).abs() < 0.05,
        "peak {}",
        monitor.peak_db
    );
    assert!(
        (monitor.rms_db - -21.07).abs() < 0.1,
        "rms {}",
        monitor.rms_db
    );
    assert_eq!(monitor.recent.len(), 32);
    assert!(monitor.recent.iter().all(|s| s.active));

    let stopped = engine.monitor_stop().unwrap();
    assert!(!stopped.active);
    assert_eq!(stopped.frames, 48_000);
    assert!(engine.monitor_stop().is_err());
    assert!(engine.monitor_start("no.such.source").is_err());
    engine.monitor_start("local.default").unwrap();
    assert!(engine.monitor_start("local.default").is_err());

    // Tap ring holds the last frames of capture (1 s ring, 1 s fed).
    let (tap_mono, tap_channels) = engine.tap_record("tap:mic.tap", 24_000).unwrap();
    assert_eq!(tap_channels, 1);
    assert_eq!(tap_mono, feed[24_000..48_000]);

    // Pre-roll default 400 ms = 19_200 frames: last frames of capture.
    assert_eq!(engine.pre_roll_frames(), 19_200);
    let history = engine.pre_roll_history();
    assert_eq!(history.retained_frames(), 19_200);
    assert_eq!(history.last_frames(19_200), feed[48_000 - 19_200..]);

    // Record requests collect from subsequent capture.
    let rec = engine.begin_record(2_400);
    assert!(engine.take_record(rec).is_none());
    let more = simulated_source_frames(48_000, 4_800);
    engine.feed_capture(&more);
    let recorded = engine.take_record(rec).unwrap();
    assert_eq!(recorded, more[..2_400]);
    // Tap ring now wraps: last 1 s of combined feed.
    let (s, _) = engine.tap_record("tap:mic.tap", 48_000).unwrap();
    assert_eq!(s.len(), 48_000);
    let mut combined = feed.clone();
    combined.extend_from_slice(&more);
    assert_eq!(s, combined[52_800 - 48_000..]);
}

#[test]
fn content_sink_frames_render_on_content_bus_and_report_status() {
    let mut engine = engine_with_duck(vec![]);
    // Prebuffer threshold is 8 quanta (3840 frames): below it nothing renders.
    assert_eq!(engine.push_content_frames(&const_stereo(0.25, 1920)), 1920);
    let out = render(&mut engine, 4);
    assert!(out.iter().all(|&s| s == 0.0), "should wait for prebuffer");
    assert_eq!(engine.content_status().queued_frames, 1920);

    // Push to 9 quanta total (4320 frames): active and rendered in full.
    assert_eq!(engine.push_content_frames(&const_stereo(0.25, 2400)), 2400);
    let status = engine.content_status();
    assert!(status.active);
    assert_eq!(status.frames_received, 4320);
    assert_eq!(status.queued_frames, 4320);
    assert_eq!(status.bus, "bus:content");
    assert_eq!(status.stream, "stream:content.sink");

    let out = render(&mut engine, 9);
    for frame in out.as_chunks::<2>().0 {
        assert!((frame[0] - 0.25).abs() < 1e-6, "{}", frame[0]);
        assert!((frame[1] - 0.25).abs() < 1e-6, "{}", frame[1]);
    }
    let status = engine.content_status();
    assert!(!status.active);
    assert_eq!(status.queued_frames, 0);
    assert_eq!(status.frames_received, 4320);

    // The content sink stream is reserved for the hub.
    let err = engine
        .play_samples("content.sink", None, const_stereo(0.1, 480), false)
        .unwrap_err();
    assert!(
        matches!(err, media_hub_audio::AudioError::InvalidParams(_)),
        "{err}"
    );
}

#[test]
fn content_sink_prebuffer_absorbs_pipewire_chunk_mismatch() {
    // Simulate the live PipeWire pattern: ~2048-frame content bursts every
    // ~42.7 ms against 10 ms engine quanta. After the 80 ms prebuffer starts,
    // the mixed output must be a continuous 0.5 with no zero-padded gaps.
    let mut engine = engine_with_duck(vec![]);
    let mut out_all = Vec::new();
    let mut pushed_frames = 0usize;
    for tick in 0..160 {
        if tick % 4 == 0 {
            engine.push_content_frames(&const_stereo(0.5, 2048));
            pushed_frames += 2048;
        }
        out_all.extend_from_slice(&render(&mut engine, 1));
    }
    let first_nonzero = out_all
        .iter()
        .position(|&s| s != 0.0)
        .expect("content should start after prebuffer");
    // 3840-frame prebuffer fills on the second 2048-frame burst (tick 4).
    assert_eq!(first_nonzero, 4 * QUANTUM_SAMPLES);
    for (i, &s) in out_all[first_nonzero..].iter().enumerate() {
        assert!(
            (s - 0.5).abs() < 1e-6,
            "gap/glitch at sample {i} after activation: {s}"
        );
    }
    let rendered_content_frames = (out_all.len() - first_nonzero) / 2;
    let status = engine.content_status();
    assert_eq!(status.frames_received as usize, pushed_frames);
    assert_eq!(
        status.queued_frames as usize,
        pushed_frames - rendered_content_frames
    );
}
