//! Voice POC spike: `media-hub talk` interactive push-to-talk TUI.
//!
//! Pipeline: PTT capture (hub audio plane via RPC) -> shared voice pipeline
//! (`media-hub-voice`: Granite ASR upload -> OpenCode/OpenRouter chat session
//! -> bounded-reply gate + phrase chunker -> Qwen3-TTS streaming PCM) -> hub
//! audio plane `append_pcm` to `tts.response` (gapless). The same shared
//! pipeline is used by the web surface; the TUI/one-shot modes here own only
//! the local audio-plane RPC and terminal handling.

use clap::Args;
use media_hub_hub::models::registry_from_config;
use media_hub_hub::{Config, RuntimePaths};
use media_hub_protocol::methods;
use media_hub_protocol::{
    AppendResult, CancelResult, PttCancelResult, PttStartResult, PttStopResult,
};
use media_hub_rpc::client::RpcClient;
use media_hub_voice::{
    CancelToken, SpeechSettings, TranscriptSource, TurnEvent, VoiceOptions, VoicePipeline,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Args)]
pub struct TalkArgs {
    /// OpenRouter/OpenCode model id for the companion chat (default from chat
    /// role options or the built-in POC default).
    #[arg(long)]
    pub chat_model: Option<String>,
    /// OpenCode workspace directory containing AGENTS.md (persona).
    #[arg(long)]
    pub chat_workspace: Option<PathBuf>,
    /// Continue an existing OpenCode session id (`ses_...`).
    #[arg(long)]
    pub chat_session: Option<String>,
    /// OpenCode agent name.
    #[arg(long)]
    pub chat_agent: Option<String>,
    /// Model role used for utterance ASR (default `asr`, Granite).
    #[arg(long, default_value = "asr")]
    pub asr_role: String,
    /// Model role used for TTS (default `tts`, Qwen3-TTS).
    #[arg(long, default_value = "tts")]
    pub tts_role: String,
    /// Optional ASR language hint (overrides role option).
    #[arg(long)]
    pub language: Option<String>,
    /// Voice override (default from TTS role options, e.g. ryan).
    #[arg(long)]
    pub voice: Option<String>,
    /// Voice instructions override (default from TTS role options).
    #[arg(long)]
    pub instructions: Option<String>,
    /// Seed override (default from TTS role options).
    #[arg(long)]
    pub seed: Option<u64>,
    /// Copy this persona file to <chat-workspace>/AGENTS.md before running.
    #[arg(long)]
    pub persona: Option<PathBuf>,
    /// Non-interactive: transcribe this WAV, chat, synthesize and play once.
    #[arg(long, value_name = "WAV")]
    pub once_file: Option<PathBuf>,
    /// Non-interactive: run one turn from typed text (skips ASR/PTT).
    #[arg(long, value_name = "TEXT")]
    pub once_text: Option<String>,
    /// Disable the bounded-reply gate (debug).
    #[arg(long)]
    pub no_gate: bool,
    /// Print/collect only; do not append TTS audio to the hub.
    #[arg(long)]
    pub mute: bool,
}

#[derive(Debug, Default, Clone, Serialize)]
struct TurnMetrics {
    turn: u64,
    record_ms: f64,
    asr_ms: f64,
    chat_ms: f64,
    tts_ttfa_ms: Option<f64>,
    end_to_first_audio_ms: Option<f64>,
    tts_total_ms: Option<f64>,
    playback_ms: Option<f64>,
    transcript: Option<String>,
    reply: Option<String>,
    gate: Option<String>,
    cost_usd: Option<f64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    session_id: Option<String>,
    phrases: usize,
    error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyEvent {
    Toggle,
    Cancel,
    Quit,
}

enum TuiState {
    Idle,
    Listening {
        turn: u64,
        ptt_id: u64,
        started: Instant,
    },
    Thinking {
        turn: u64,
        stage: &'static str,
        turn_requested: Instant,
        cancel: CancelToken,
    },
    Speaking {
        turn: u64,
        turn_requested: Instant,
        cancel: CancelToken,
    },
}

impl TuiState {
    fn turn(&self) -> Option<u64> {
        match self {
            TuiState::Idle => None,
            TuiState::Listening { turn, .. }
            | TuiState::Thinking { turn, .. }
            | TuiState::Speaking { turn, .. } => Some(*turn),
        }
    }
}

/// Entry point used by main (async): run the blocking talk loop on a worker.
pub async fn talk_command(
    args: TalkArgs,
    config: Config,
    paths: RuntimePaths,
    json: bool,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || run_talk_blocking(args, config, paths, json))
        .await
        .map_err(|err| format!("talk task failed: {err}"))?
}

fn build_pipeline(
    args: &TalkArgs,
    config: &Config,
    paths: &RuntimePaths,
) -> Result<Arc<VoicePipeline>, String> {
    let registry = registry_from_config(config);
    let speech = SpeechSettings {
        chars_per_second: config.speech.chars_per_second,
        max_auto_speak_chars: config.speech.max_auto_speak_chars,
        max_auto_speak_estimate_ms: config.speech.max_auto_speak_estimate_ms,
        max_phrase_chars: config.speech.max_phrase_chars,
        gate_enabled: !args.no_gate,
        mute: args.mute,
    };
    let options = VoiceOptions {
        asr_role: args.asr_role.clone(),
        tts_role: args.tts_role.clone(),
        language: args.language.clone(),
        voice: args.voice.clone(),
        instructions: args.instructions.clone(),
        seed: args.seed,
        chat_model: args.chat_model.clone(),
        chat_workspace: args.chat_workspace.clone(),
        chat_session: args.chat_session.clone(),
        chat_agent: args.chat_agent.clone(),
        chat_binary: None,
        persona_source: args.persona.clone(),
    };
    let pipeline = VoicePipeline::from_registry(&registry, speech, options, &paths.state_dir)
        .map_err(|err| err.to_string())?;
    Ok(Arc::new(pipeline))
}

fn run_talk_blocking(
    args: TalkArgs,
    config: Config,
    paths: RuntimePaths,
    json: bool,
) -> Result<(), String> {
    let pipeline = build_pipeline(&args, &config, &paths)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("create runtime: {err}"))?;
    rt.block_on(rpc_connect(&paths))?;
    if let Some(file) = &args.once_file {
        return run_once(&rt, &pipeline, &paths, Some(file), None, json);
    }
    if let Some(text) = &args.once_text {
        return run_once(&rt, &pipeline, &paths, None, Some(text), json);
    }
    run_tui(&rt, pipeline, &paths)
}

fn print_setup(pipeline: &VoicePipeline, paths: &RuntimePaths) {
    let info = pipeline.info();
    println!("media-hub talk — POC companion voice loop");
    println!(
        "  ASR:  {} @ {}  (role asr, lang={})",
        info.asr_deployment,
        info.asr_endpoint,
        info.asr_language.as_deref().unwrap_or("auto")
    );
    println!(
        "  Chat: {}  (OpenCode workspace {})",
        info.chat_model, info.chat_workspace
    );
    println!(
        "  TTS:  {} @ {}  (voice={}, instruct={}, seed={})",
        info.tts_model,
        info.tts_endpoint,
        info.voice.as_deref().unwrap_or("(default)"),
        info.instructions.as_deref().unwrap_or("(none)"),
        info.seed
            .map(|s| s.to_string())
            .unwrap_or_else(|| "(default)".to_owned())
    );
    println!("  audio: hub daemon {}", paths.socket_path.display());
    println!("  PTT: Space/Enter toggle · Esc cancel · q/Ctrl-C quit");
}

fn print_metrics(metrics: &TurnMetrics) {
    let opt = |value: Option<f64>| {
        value
            .map(|v| format!("{v:.0}ms"))
            .unwrap_or_else(|| "-".to_owned())
    };
    println!(
        "[turn {}] record={:.0}ms asr={:.0}ms chat={:.0}ms tts_first={} end_to_audio={} tts_total={} playback={}{}{}",
        metrics.turn,
        metrics.record_ms,
        metrics.asr_ms,
        metrics.chat_ms,
        opt(metrics.tts_ttfa_ms),
        opt(metrics.end_to_first_audio_ms),
        opt(metrics.tts_total_ms),
        opt(metrics.playback_ms),
        metrics
            .cost_usd
            .map(|cost| format!(" cost=${cost:.4}"))
            .unwrap_or_default(),
        metrics
            .gate
            .as_ref()
            .map(|gate| format!(" gate={gate}"))
            .unwrap_or_default()
    );
    if let Some(error) = &metrics.error {
        println!("  [error] {error}");
    }
}

async fn rpc_connect(paths: &RuntimePaths) -> Result<RpcClient, String> {
    RpcClient::connect(&paths.socket_path).await.map_err(|err| {
        format!(
            "cannot reach media-hub daemon at {}: {err}\n  hint: start `media-hub --config <config> serve` in another terminal",
            paths.socket_path.display()
        )
    })
}

async fn call_rpc<T: DeserializeOwned>(
    paths: &RuntimePaths,
    method: &str,
    params: Option<Value>,
) -> Result<T, String> {
    let mut client = rpc_connect(paths).await?;
    let value = client
        .call(method, params)
        .await
        .map_err(|err| format!("{method}: {err}"))?;
    serde_json::from_value(value).map_err(|err| format!("unexpected {method} response: {err}"))
}

async fn rpc_ptt_start(paths: &RuntimePaths) -> Result<PttStartResult, String> {
    call_rpc(paths, methods::AUDIO_PTT_START, Some(json!({}))).await
}

async fn rpc_ptt_stop(paths: &RuntimePaths, id: u64, out: &Path) -> Result<PttStopResult, String> {
    call_rpc(
        paths,
        methods::AUDIO_PTT_STOP,
        Some(json!({"id": id, "out": out.display().to_string()})),
    )
    .await
}

async fn rpc_ptt_cancel(paths: &RuntimePaths, id: u64) -> Result<PttCancelResult, String> {
    call_rpc(paths, methods::AUDIO_PTT_CANCEL, Some(json!({"id": id}))).await
}

async fn rpc_append_pcm(paths: &RuntimePaths, file: &Path) -> Result<AppendResult, String> {
    call_rpc(
        paths,
        methods::AUDIO_APPEND_PCM,
        Some(json!({
            "file": file.display().to_string(),
            "stream": "tts.response",
            "class": "response",
            "sample_rate": 24000,
            "channels": 1,
        })),
    )
    .await
}

async fn rpc_cancel(paths: &RuntimePaths, stream: &str) -> Result<CancelResult, String> {
    call_rpc(
        paths,
        methods::AUDIO_CANCEL,
        Some(json!({"stream": stream})),
    )
    .await
}

fn spawn_turn_worker(
    pipeline: Arc<VoicePipeline>,
    turn: u64,
    wav: PathBuf,
    tx: Sender<TurnEvent>,
    cancel: CancelToken,
) {
    thread::spawn(move || {
        let bytes = match fs::read(&wav) {
            Ok(bytes) => bytes,
            Err(err) => {
                let _ = tx.send(TurnEvent::Error {
                    turn,
                    stage: "ptt",
                    message: format!("read recording {}: {err}", wav.display()),
                });
                return;
            }
        };
        let filename = wav
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("input.wav")
            .to_owned();
        let _ = pipeline.run_turn_wav(turn, &bytes, &filename, &cancel, &mut |event| {
            let _ = tx.send(event);
        });
    });
}

fn start_listening(
    rt: &tokio::runtime::Runtime,
    paths: &RuntimePaths,
    turn: u64,
) -> Result<TuiState, String> {
    let started = rt.block_on(rpc_ptt_start(paths))?;
    println!("[listening] ● recording… (Space/Enter to stop, Esc to cancel)");
    Ok(TuiState::Listening {
        turn,
        ptt_id: started.id,
        started: Instant::now(),
    })
}

fn run_tui(
    rt: &tokio::runtime::Runtime,
    pipeline: Arc<VoicePipeline>,
    paths: &RuntimePaths,
) -> Result<(), String> {
    let temp_dir = paths.state_dir.join("talk");
    fs::create_dir_all(&temp_dir)
        .map_err(|err| format!("create temp dir {}: {err}", temp_dir.display()))?;
    let input_wav = temp_dir.join("input.wav");
    print_setup(&pipeline, paths);
    let raw = RawMode::enter()?;
    let key_rx = spawn_key_reader()?;
    let (event_tx, event_rx) = mpsc::channel::<TurnEvent>();
    let mut state = TuiState::Idle;
    let mut next_turn = 1u64;
    let mut metrics = TurnMetrics::default();
    let mut playback_started: Option<Instant> = None;
    let mut appended_ms: u64 = 0;
    let mut tts_done = false;
    println!("ready — press Space or Enter to talk");

    loop {
        let mut quit = false;
        // Drain key presses.
        loop {
            match key_rx.try_recv() {
                Ok(KeyEvent::Quit) => {
                    quit = true;
                    break;
                }
                Ok(KeyEvent::Cancel) => match &state {
                    TuiState::Listening { ptt_id, .. } => {
                        let id = *ptt_id;
                        let _ = rt.block_on(rpc_ptt_cancel(paths, id));
                        println!("[idle] recording discarded");
                        state = TuiState::Idle;
                    }
                    TuiState::Speaking { cancel, .. } => {
                        cancel.cancel();
                        let _ = rt.block_on(rpc_cancel(paths, "tts.response"));
                        println!("[idle] (cancelled)");
                        state = TuiState::Idle;
                    }
                    TuiState::Thinking { cancel, .. } => {
                        cancel.cancel();
                        println!("[idle] (cancelled)");
                        state = TuiState::Idle;
                    }
                    TuiState::Idle => {}
                },
                Ok(KeyEvent::Toggle) => match &state {
                    TuiState::Idle => {
                        let turn = next_turn;
                        next_turn += 1;
                        metrics = TurnMetrics {
                            turn,
                            ..Default::default()
                        };
                        match start_listening(rt, paths, turn) {
                            Ok(next) => state = next,
                            Err(err) => {
                                println!("[error] cannot start PTT: {err}");
                            }
                        }
                    }
                    TuiState::Listening {
                        turn,
                        ptt_id,
                        started,
                    } => {
                        let turn = *turn;
                        let id = *ptt_id;
                        let record_ms = started.elapsed().as_secs_f64() * 1000.0;
                        match rt.block_on(rpc_ptt_stop(paths, id, &input_wav)) {
                            Ok(result) => {
                                metrics.record_ms = record_ms;
                                if result.frames < 96 {
                                    println!(
                                        "[idle] recording too short ({:.0} ms) — hold a bit longer",
                                        record_ms
                                    );
                                    state = TuiState::Idle;
                                } else if result.peak_db < -50.0 {
                                    println!(
                                        "[idle] heard only silence (peak {:.1} dBFS) — check the headset mic",
                                        result.peak_db
                                    );
                                    state = TuiState::Idle;
                                } else {
                                    println!(
                                        "[thinking] transcript… (recorded {:.2} s, peak {:.1} dBFS)",
                                        result.seconds, result.peak_db
                                    );
                                    let turn_requested = Instant::now();
                                    let cancel = CancelToken::new();
                                    spawn_turn_worker(
                                        pipeline.clone(),
                                        turn,
                                        input_wav.clone(),
                                        event_tx.clone(),
                                        cancel.clone(),
                                    );
                                    state = TuiState::Thinking {
                                        turn,
                                        stage: "asr",
                                        turn_requested,
                                        cancel,
                                    };
                                }
                            }
                            Err(err) => {
                                println!("[error] stop PTT failed: {err}");
                                state = TuiState::Idle;
                            }
                        }
                    }
                    TuiState::Thinking { stage, .. } => {
                        println!("[thinking] still working on {stage}…");
                    }
                    TuiState::Speaking { cancel, .. } => {
                        // PTT while speaking cancels TTS and starts listening.
                        cancel.cancel();
                        let _ = rt.block_on(rpc_cancel(paths, "tts.response"));
                        println!("[idle] interrupted — listening for new turn");
                        let turn = next_turn;
                        next_turn += 1;
                        metrics = TurnMetrics {
                            turn,
                            ..Default::default()
                        };
                        match start_listening(rt, paths, turn) {
                            Ok(next) => {
                                state = next;
                            }
                            Err(err) => {
                                println!("[error] cannot start PTT: {err}");
                                state = TuiState::Idle;
                            }
                        }
                    }
                },
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    quit = true;
                    break;
                }
            }
        }
        if quit {
            break;
        }
        // Drain turn worker events.
        while let Ok(event) = event_rx.try_recv() {
            let current_turn = state.turn();
            match event {
                TurnEvent::Transcript {
                    turn,
                    source,
                    text,
                    elapsed_ms,
                } if current_turn == Some(turn) => {
                    if let TuiState::Thinking {
                        cancel,
                        turn_requested,
                        ..
                    } = &state
                    {
                        let cancel = cancel.clone();
                        let turn_requested = *turn_requested;
                        if source == TranscriptSource::Asr {
                            println!("you: {text}  [asr {elapsed_ms:.0} ms]");
                        } else {
                            println!("you: {text}");
                        }
                        metrics.transcript = Some(text);
                        metrics.asr_ms = elapsed_ms;
                        state = TuiState::Thinking {
                            turn,
                            stage: "chat",
                            turn_requested,
                            cancel,
                        };
                    }
                }
                TurnEvent::TranscriptEmpty { turn } if current_turn == Some(turn) => {
                    println!("[idle] (no speech heard)");
                    state = TuiState::Idle;
                }
                TurnEvent::Reply {
                    turn,
                    text,
                    elapsed_ms,
                    cost_usd,
                    input_tokens,
                    output_tokens,
                    session_id,
                    plan,
                } if current_turn == Some(turn) => {
                    println!("companion: {text}");
                    metrics.reply = Some(text);
                    metrics.chat_ms = elapsed_ms;
                    metrics.cost_usd = cost_usd;
                    metrics.input_tokens = input_tokens;
                    metrics.output_tokens = output_tokens;
                    metrics.session_id = session_id;
                    metrics.gate = Some(plan.gate);
                    metrics.phrases = plan.phrases.len();
                    if let Some(held) = &plan.held {
                        println!("  [held reply — not auto-spoken]\n{held}");
                    }
                    let (turn_requested, cancel) = match &state {
                        TuiState::Thinking {
                            turn_requested,
                            cancel,
                            ..
                        } => (*turn_requested, cancel.clone()),
                        _ => (Instant::now(), CancelToken::new()),
                    };
                    if pipeline.settings().mute || plan.phrases.is_empty() {
                        println!("  [mute] no audio played");
                        state = TuiState::Idle;
                        print_metrics(&metrics);
                    } else {
                        println!("[speaking] ▸ {} phrase(s)", plan.phrases.len());
                        playback_started = None;
                        appended_ms = 0;
                        tts_done = false;
                        state = TuiState::Speaking {
                            turn,
                            turn_requested,
                            cancel,
                        };
                    }
                }
                TurnEvent::AudioChunk {
                    turn,
                    pcm,
                    first_chunk_ms,
                } if current_turn == Some(turn) => {
                    if pipeline.settings().mute {
                        continue;
                    }
                    if let TuiState::Speaking { turn_requested, .. } = &state {
                        let turn_requested = *turn_requested;
                        let chunk_path = temp_dir.join(format!("turn-{turn}-chunk.pcm"));
                        if let Err(err) = fs::write(&chunk_path, &pcm) {
                            metrics.error = Some(format!("write chunk failed: {err}"));
                            continue;
                        }
                        match rt.block_on(rpc_append_pcm(paths, &chunk_path)) {
                            Ok(result) => {
                                if playback_started.is_none() {
                                    playback_started = Some(Instant::now());
                                    metrics.end_to_first_audio_ms =
                                        Some(turn_requested.elapsed().as_secs_f64() * 1000.0);
                                }
                                if first_chunk_ms.is_some() {
                                    metrics.tts_ttfa_ms = first_chunk_ms;
                                }
                                appended_ms += result.duration_ms;
                            }
                            Err(err) => {
                                metrics.error = Some(format!("audio append failed: {err}"));
                            }
                        }
                    }
                }
                TurnEvent::TtsDone {
                    turn,
                    total_ms,
                    first_chunk_ms,
                    phrases,
                    ..
                } if current_turn == Some(turn) => {
                    if let TuiState::Speaking { .. } = &state {
                        tts_done = true;
                        metrics.tts_total_ms = Some(total_ms);
                        metrics.phrases = phrases;
                        if first_chunk_ms.is_some() {
                            metrics.tts_ttfa_ms = first_chunk_ms;
                        }
                        if pipeline.settings().mute || appended_ms == 0 {
                            print_metrics(&metrics);
                            state = TuiState::Idle;
                        }
                    }
                }
                TurnEvent::Error {
                    turn,
                    stage,
                    message,
                } if current_turn == Some(turn) => {
                    println!("[error] {stage}: {message}");
                    let _ = rt.block_on(rpc_cancel(paths, "tts.response"));
                    metrics.error = Some(format!("{stage}: {message}"));
                    print_metrics(&metrics);
                    state = TuiState::Idle;
                }
                TurnEvent::Cancelled { turn } if current_turn == Some(turn) => {
                    let _ = rt.block_on(rpc_cancel(paths, "tts.response"));
                    state = TuiState::Idle;
                }
                _ => {}
            }
        }
        // Finish the turn once TTS is done and appended audio has played out.
        if let TuiState::Speaking { .. } = &state {
            if pipeline.settings().mute {
                state = TuiState::Idle;
            } else if tts_done {
                if let Some(started) = playback_started {
                    if started.elapsed() >= Duration::from_millis(appended_ms + 120) {
                        metrics.playback_ms = Some(appended_ms as f64);
                        print_metrics(&metrics);
                        println!("ready — press Space or Enter to talk");
                        state = TuiState::Idle;
                    }
                } else if tts_done {
                    // Done with no audio appended (all cancelled or failed).
                    let _ = rt.block_on(rpc_cancel(paths, "tts.response"));
                    print_metrics(&metrics);
                    state = TuiState::Idle;
                }
            }
        }
        thread::sleep(Duration::from_millis(8));
    }
    // Cleanup: stop any active capture/playback.
    if let TuiState::Listening { ptt_id, .. } = &state {
        let _ = rt.block_on(rpc_ptt_cancel(paths, *ptt_id));
    }
    let _ = rt.block_on(rpc_cancel(paths, "tts.response"));
    drop(raw);
    let _ = event_tx;
    let _ = event_rx;
    println!("bye");
    Ok(())
}

fn run_once(
    rt: &tokio::runtime::Runtime,
    pipeline: &Arc<VoicePipeline>,
    paths: &RuntimePaths,
    file: Option<&PathBuf>,
    text: Option<&String>,
    json: bool,
) -> Result<(), String> {
    let started = Instant::now();
    let temp_dir = paths.state_dir.join("talk");
    fs::create_dir_all(&temp_dir)
        .map_err(|err| format!("create temp dir {}: {err}", temp_dir.display()))?;
    let chunk_path = temp_dir.join("once-chunk.pcm");
    let mut metrics = TurnMetrics {
        turn: 1,
        ..Default::default()
    };
    let cancel = CancelToken::new();
    let mut playback_started: Option<Instant> = None;
    let mut appended_ms: u64 = 0;
    let mut error: Option<String> = None;

    let mut on_event = |event: TurnEvent| match event {
        TurnEvent::Transcript {
            source,
            text,
            elapsed_ms,
            ..
        } => {
            metrics.transcript = Some(text.clone());
            metrics.asr_ms = elapsed_ms;
            if !json {
                if source == TranscriptSource::Asr {
                    println!("you: {text}  [asr {elapsed_ms:.0} ms]");
                } else {
                    println!("you: {text}");
                }
            }
        }
        TurnEvent::TranscriptEmpty { .. } => {}
        TurnEvent::Reply {
            text,
            elapsed_ms,
            cost_usd,
            input_tokens,
            output_tokens,
            session_id,
            plan,
            ..
        } => {
            metrics.reply = Some(text.clone());
            metrics.chat_ms = elapsed_ms;
            metrics.cost_usd = cost_usd;
            metrics.input_tokens = input_tokens;
            metrics.output_tokens = output_tokens;
            metrics.session_id = session_id;
            metrics.gate = Some(plan.gate.clone());
            metrics.phrases = plan.phrases.len();
            if !json {
                println!("companion: {text}");
                if let Some(held) = &plan.held {
                    println!("  [held reply — not auto-spoken]\n{held}");
                }
            }
        }
        TurnEvent::AudioChunk {
            pcm,
            first_chunk_ms,
            ..
        } => {
            if let Some(ms) = first_chunk_ms {
                metrics.tts_ttfa_ms = Some(ms);
            }
            if let Err(err) = fs::write(&chunk_path, &pcm) {
                metrics.error = Some(format!("write chunk failed: {err}"));
                error = Some(format!("write chunk failed: {err}"));
                return;
            }
            match rt.block_on(rpc_append_pcm(paths, &chunk_path)) {
                Ok(result) => {
                    if playback_started.is_none() {
                        playback_started = Some(Instant::now());
                        metrics.end_to_first_audio_ms =
                            Some(started.elapsed().as_secs_f64() * 1000.0);
                    }
                    appended_ms += result.duration_ms;
                }
                Err(err) => {
                    metrics.error = Some(format!("audio append failed: {err}"));
                    error = Some(format!("audio append failed: {err}"));
                }
            }
        }
        TurnEvent::TtsDone {
            total_ms,
            first_chunk_ms,
            phrases,
            ..
        } => {
            metrics.tts_total_ms = Some(total_ms);
            if first_chunk_ms.is_some() {
                metrics.tts_ttfa_ms = first_chunk_ms;
            }
            metrics.phrases = phrases;
        }
        TurnEvent::Error { stage, message, .. } => {
            metrics.error = Some(format!("{stage}: {message}"));
            error = Some(format!("{stage}: {message}"));
        }
        TurnEvent::Cancelled { .. } => {
            error = Some("cancelled".to_owned());
        }
    };

    let summary = if let Some(file) = file {
        let wav = fs::read(file).map_err(|err| format!("read {}: {err}", file.display()))?;
        let filename = file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("input.wav");
        pipeline.run_turn_wav(1, &wav, filename, &cancel, &mut on_event)
    } else if let Some(text) = text {
        pipeline.run_turn_text(1, text, &cancel, &mut on_event)
    } else {
        return Err("missing --once-file".to_owned());
    };
    if let Some(err) = error {
        return Err(err);
    }
    if summary.reply.is_none() {
        metrics.transcript = summary.transcript.clone();
        metrics.asr_ms = summary.timings.asr_ms;
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&metrics).map_err(|e| e.to_string())?
            );
        } else {
            println!("(no speech heard)");
        }
        return Ok(());
    }
    if let Some(started) = playback_started {
        let deadline = Duration::from_millis(appended_ms + 60);
        let elapsed = started.elapsed();
        if elapsed < deadline {
            thread::sleep(deadline - elapsed);
        }
    }
    metrics.playback_ms = Some(appended_ms as f64);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&metrics).map_err(|e| e.to_string())?
        );
    } else {
        print_metrics(&metrics);
    }
    Ok(())
}

struct RawMode {
    device: String,
    saved: String,
}

impl RawMode {
    fn enter() -> Result<Self, String> {
        let mut last_error = String::new();
        for device in ["/dev/tty", "/dev/stdin"] {
            let output = Command::new("stty")
                .args(["-F", device, "-g"])
                .output()
                .map_err(|err| format!("failed to run stty: {err}"))?;
            if !output.status.success() {
                last_error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                continue;
            }
            let saved = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if saved.is_empty() {
                continue;
            }
            // Keep output processing (OPOST/ONLCR) enabled so newlines return
            // to column 0; only disable canonical input, echo, and ISIG.
            let status = Command::new("stty")
                .args([
                    "-F", device, "-icanon", "-echo", "-isig", "min", "1", "time", "0",
                ])
                .status()
                .map_err(|err| format!("failed to set raw mode: {err}"))?;
            if !status.success() {
                last_error = format!("stty raw input failed on {device}");
                continue;
            }
            return Ok(Self {
                device: device.to_owned(),
                saved,
            });
        }
        Err(format!(
            "stdin is not a TTY ({last_error}); use --once-text or --once-file for non-interactive runs"
        ))
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = Command::new("stty")
            .args(["-F", &self.device, &self.saved])
            .status();
    }
}

fn spawn_key_reader() -> Result<Receiver<KeyEvent>, String> {
    let mut tty = fs::File::open("/dev/tty")
        .or_else(|_| fs::File::open("/dev/stdin"))
        .map_err(|err| format!("cannot open terminal for input: {err}"))?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut byte = [0u8; 1];
        loop {
            match tty.read(&mut byte) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let event = match byte[0] {
                        b' ' | b'\r' | b'\n' => Some(KeyEvent::Toggle),
                        0x1b => Some(KeyEvent::Cancel),
                        b'q' | b'Q' | 0x03 => Some(KeyEvent::Quit),
                        _ => None,
                    };
                    if let Some(event) = event {
                        if tx.send(event).is_err() {
                            break;
                        }
                    }
                }
            }
        }
        let _ = tx.send(KeyEvent::Quit);
    });
    Ok(rx)
}
