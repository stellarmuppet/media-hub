//! Voice POC spike: `media-hub talk` interactive push-to-talk TUI.
//!
//! Pipeline: PTT capture (hub audio plane via RPC) -> Granite ASR upload ->
//! OpenCode/OpenRouter chat session -> phrase chunker -> Qwen3-TTS streaming
//! PCM -> hub audio plane `append` to `tts.response` (gapless). The same
//! pipeline is available non-interactively with `--once-file` / `--once-text`.

use clap::Args;
use media_hub_hub::models::registry_from_config;
use media_hub_hub::{Config, RuntimePaths};
use media_hub_models::opencode::{OpenCodeChat, OpenCodeConfig};
use media_hub_models::speech::{gate_reply, split_phrases, GateDecision};
use media_hub_models::{LoomClient, SpeechRequest};
use media_hub_protocol::methods;
use media_hub_protocol::{
    AppendResult, CancelResult, PttCancelResult, PttStartResult, PttStopResult,
};
use media_hub_rpc::client::RpcClient;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

pub const DEFAULT_CHAT_MODEL: &str = "openrouter/~deepseek/deepseek-v4-flash-latest";

pub const DEFAULT_PERSONA_AGENTS_MD: &str = r#"# Companion (voice POC)

You are the user's personal voice companion: a sharp, dry, shit-talking friend
who gives quick, funny, useful answers.

Rules for every reply:
- Your reply will be spoken aloud by text-to-speech. Use plain spoken English
  and usually reply in one or two short sentences (under 25 words when a quip
  works).
- Never use markdown, bullet lists, code blocks, tables, URLs, emojis, or
  stage directions like (laughs).
- Do not call tools or inspect files. Answer directly from the conversation;
  if you don't know something, say so in one line and maybe make a joke about
  it.
- Be playfully rude and sarcastic, but never hateful, slurring, or genuinely
  cruel. You're a friend teasing them, not an enemy.
- Keep continuity with the conversation; don't explain that you're an AI.
"#;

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

struct TalkSetup {
    asr_client: LoomClient,
    asr_deployment: String,
    asr_language: Option<String>,
    tts_client: LoomClient,
    tts_model: String,
    voice: Option<String>,
    instructions: Option<String>,
    seed: Option<u64>,
    opencode: Arc<OpenCodeChat>,
    chat_model_label: String,
    workspace: PathBuf,
    max_auto_chars: usize,
    max_estimate_ms: u64,
    chars_per_second: f64,
    max_phrase_chars: usize,
    gate_enabled: bool,
    mute: bool,
    temp_dir: PathBuf,
    input_wav: PathBuf,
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

enum TurnEvent {
    AsrDone {
        turn: u64,
        text: String,
        elapsed_ms: f64,
    },
    AsrEmpty {
        turn: u64,
    },
    Reply {
        turn: u64,
        text: String,
        elapsed_ms: f64,
        cost_usd: Option<f64>,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        session_id: Option<String>,
    },
    AudioChunk {
        turn: u64,
        file: PathBuf,
        first_chunk_ms: Option<f64>,
    },
    TtsDone {
        turn: u64,
        total_ms: f64,
        first_chunk_ms: Option<f64>,
        phrases: usize,
    },
    Error {
        turn: u64,
        stage: &'static str,
        message: String,
    },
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
        cancel: Arc<AtomicBool>,
    },
    Speaking {
        turn: u64,
        turn_requested: Instant,
        cancel: Arc<AtomicBool>,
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

fn build_setup(
    args: &TalkArgs,
    config: &Config,
    paths: &RuntimePaths,
) -> Result<TalkSetup, String> {
    let registry = registry_from_config(config);
    let asr_binding = registry
        .binding(&args.asr_role)
        .ok_or_else(|| {
            format!(
                "no model role '{}' configured; add [models.roles.{}] (Granite endpoint) to config.toml",
                args.asr_role, args.asr_role
            )
        })?
        .clone();
    let asr_client = registry
        .client_for(&args.asr_role)
        .map_err(|err| format!("ASR role '{}': {err}", args.asr_role))?;
    let tts_binding = registry
        .binding(&args.tts_role)
        .ok_or_else(|| {
            format!(
                "no model role '{}' configured; add [models.roles.{}] (Qwen3-TTS endpoint) to config.toml",
                args.tts_role, args.tts_role
            )
        })?
        .clone();
    let tts_client = registry
        .client_for(&args.tts_role)
        .map_err(|err| format!("TTS role '{}': {err}", args.tts_role))?;

    let chat_binding = registry.binding("chat");
    let chat_option = |key: &str| -> Option<String> {
        chat_binding
            .and_then(|binding| binding.option_str(key))
            .map(str::to_owned)
    };
    let chat_model = args
        .chat_model
        .clone()
        .or_else(|| chat_option("model"))
        .unwrap_or_else(|| DEFAULT_CHAT_MODEL.to_owned());
    let workspace = args
        .chat_workspace
        .clone()
        .or_else(|| chat_option("workspace").map(PathBuf::from))
        .unwrap_or_else(|| paths.state_dir.join("companion"));
    fs::create_dir_all(&workspace)
        .map_err(|err| format!("create chat workspace {}: {err}", workspace.display()))?;
    let agents_path = workspace.join("AGENTS.md");
    if let Some(persona) = &args.persona {
        let text = fs::read_to_string(persona)
            .map_err(|err| format!("read persona {}: {err}", persona.display()))?;
        fs::write(&agents_path, text)
            .map_err(|err| format!("write {}: {err}", agents_path.display()))?;
    } else if !agents_path.exists() {
        fs::write(&agents_path, DEFAULT_PERSONA_AGENTS_MD)
            .map_err(|err| format!("write {}: {err}", agents_path.display()))?;
    }
    let mut opencode_config = OpenCodeConfig::new(workspace.clone());
    opencode_config.binary = chat_option("binary").unwrap_or_else(|| "opencode".to_owned());
    opencode_config.model = Some(chat_model.clone());
    opencode_config.agent = args.chat_agent.clone().or_else(|| chat_option("agent"));
    opencode_config.session = args.chat_session.clone().or_else(|| chat_option("session"));
    opencode_config.timeout = Duration::from_secs(120);

    let temp_dir = paths.state_dir.join("talk");
    fs::create_dir_all(&temp_dir)
        .map_err(|err| format!("create temp dir {}: {err}", temp_dir.display()))?;

    let asr_deployment = asr_binding.deployment.clone();
    let asr_language = args
        .language
        .clone()
        .or_else(|| asr_binding.option_str("language").map(str::to_owned));
    let tts_model = tts_binding.deployment.clone();
    let voice = args
        .voice
        .clone()
        .or_else(|| tts_binding.option_str("voice").map(str::to_owned));
    let instructions = args
        .instructions
        .clone()
        .or_else(|| tts_binding.option_str("instructions").map(str::to_owned));
    let seed = args.seed.or_else(|| tts_binding.option_u64("seed"));

    Ok(TalkSetup {
        asr_client,
        asr_deployment,
        asr_language,
        tts_client,
        tts_model,
        voice,
        instructions,
        seed,
        opencode: Arc::new(OpenCodeChat::new(opencode_config)),
        chat_model_label: chat_model,
        workspace,
        max_auto_chars: config.speech.max_auto_speak_chars,
        max_estimate_ms: config.speech.max_auto_speak_estimate_ms,
        chars_per_second: config.speech.chars_per_second,
        max_phrase_chars: config.speech.max_phrase_chars,
        gate_enabled: !args.no_gate,
        mute: args.mute,
        input_wav: temp_dir.join("input.wav"),
        temp_dir,
    })
}

fn run_talk_blocking(
    args: TalkArgs,
    config: Config,
    paths: RuntimePaths,
    json: bool,
) -> Result<(), String> {
    let setup = Arc::new(build_setup(&args, &config, &paths)?);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("create runtime: {err}"))?;
    rt.block_on(rpc_connect(&paths))?;
    if let Some(file) = &args.once_file {
        return run_once(&rt, &setup, &paths, Some(file), None, json);
    }
    if let Some(text) = &args.once_text {
        return run_once(&rt, &setup, &paths, None, Some(text), json);
    }
    run_tui(&rt, setup, &paths)
}

fn print_setup(setup: &TalkSetup, paths: &RuntimePaths) {
    println!("media-hub talk — POC companion voice loop");
    println!(
        "  ASR:  {} @ {}  (role asr, lang={})",
        setup.asr_deployment,
        setup.asr_client.endpoint(),
        setup.asr_language.as_deref().unwrap_or("auto")
    );
    println!(
        "  Chat: {}  (OpenCode workspace {})",
        setup.chat_model_label,
        setup.workspace.display()
    );
    println!(
        "  TTS:  {} @ {}  (voice={}, instruct={}, seed={})",
        setup.tts_model,
        setup.tts_client.endpoint(),
        setup.voice.as_deref().unwrap_or("(default)"),
        setup.instructions.as_deref().unwrap_or("(none)"),
        setup
            .seed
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

fn spawn_asr_worker(setup: Arc<TalkSetup>, turn: u64, wav: PathBuf, tx: Sender<TurnEvent>) {
    thread::spawn(move || {
        match setup.asr_client.transcribe_file(
            &wav,
            &setup.asr_deployment,
            setup.asr_language.as_deref(),
            None,
        ) {
            Ok(transcription) => {
                let text = transcription.text.trim().to_owned();
                if text.is_empty() {
                    let _ = tx.send(TurnEvent::AsrEmpty { turn });
                } else {
                    let _ = tx.send(TurnEvent::AsrDone {
                        turn,
                        text,
                        elapsed_ms: transcription.elapsed_ms,
                    });
                }
            }
            Err(err) => {
                let _ = tx.send(TurnEvent::Error {
                    turn,
                    stage: "asr",
                    message: err.to_string(),
                });
            }
        }
    });
}

fn spawn_chat_worker(setup: Arc<TalkSetup>, turn: u64, prompt: String, tx: Sender<TurnEvent>) {
    thread::spawn(move || match setup.opencode.chat(&prompt) {
        Ok(reply) if !reply.text.trim().is_empty() => {
            let _ = tx.send(TurnEvent::Reply {
                turn,
                text: reply.text,
                elapsed_ms: reply.elapsed_ms,
                cost_usd: reply.cost_usd,
                input_tokens: reply.input_tokens,
                output_tokens: reply.output_tokens,
                session_id: reply.session_id,
            });
        }
        Ok(_) => {
            let _ = tx.send(TurnEvent::Error {
                turn,
                stage: "chat",
                message: "companion returned an empty reply".to_owned(),
            });
        }
        Err(err) => {
            let _ = tx.send(TurnEvent::Error {
                turn,
                stage: "chat",
                message: err.to_string(),
            });
        }
    });
}

fn spawn_tts_worker(
    setup: Arc<TalkSetup>,
    turn: u64,
    phrases: Vec<String>,
    tx: Sender<TurnEvent>,
    cancel: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let turn_dir = setup.temp_dir.join(format!("turn-{turn}"));
        let _ = fs::create_dir_all(&turn_dir);
        let started = Instant::now();
        let mut first_chunk_ms: Option<f64> = None;
        let mut chunk_index = 0usize;
        let phrase_count = phrases.len();
        for phrase in &phrases {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let request = SpeechRequest {
                model: setup.tts_model.clone(),
                input: phrase.clone(),
                voice: setup.voice.clone(),
                instructions: setup.instructions.clone(),
                seed: setup.seed,
                speed: None,
            };
            let mut on_chunk = |chunk: &[u8]| {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if first_chunk_ms.is_none() {
                    first_chunk_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                }
                let file = turn_dir.join(format!("chunk-{chunk_index:03}.pcm"));
                chunk_index += 1;
                if fs::write(&file, chunk).is_ok() {
                    let notify = if chunk_index == 1 {
                        first_chunk_ms
                    } else {
                        None
                    };
                    let _ = tx.send(TurnEvent::AudioChunk {
                        turn,
                        file,
                        first_chunk_ms: notify,
                    });
                }
            };
            match setup.tts_client.speak_stream(&request, &mut on_chunk) {
                Ok(_) => {}
                Err(err) => {
                    let _ = tx.send(TurnEvent::Error {
                        turn,
                        stage: "tts",
                        message: err.to_string(),
                    });
                    return;
                }
            }
        }
        if !cancel.load(Ordering::Relaxed) {
            let _ = tx.send(TurnEvent::TtsDone {
                turn,
                total_ms: started.elapsed().as_secs_f64() * 1000.0,
                first_chunk_ms,
                phrases: phrase_count,
            });
        }
    });
}

fn phrases_for_reply(
    setup: &TalkSetup,
    text: &str,
) -> (Vec<String>, Option<String>, Option<String>) {
    if !setup.gate_enabled {
        return (
            split_phrases(text, setup.max_phrase_chars),
            Some("speak (gate off)".to_owned()),
            None,
        );
    }
    match gate_reply(
        text,
        setup.max_auto_chars,
        setup.max_estimate_ms,
        setup.chars_per_second,
    ) {
        GateDecision::Speak { text } => (
            split_phrases(&text, setup.max_phrase_chars),
            Some("speak".to_owned()),
            None,
        ),
        GateDecision::Offer {
            offer,
            full_text,
            reason,
            ..
        } => (
            split_phrases(&offer, setup.max_phrase_chars),
            Some(format!("offer ({reason})")),
            Some(full_text),
        ),
    }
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
    setup: Arc<TalkSetup>,
    paths: &RuntimePaths,
) -> Result<(), String> {
    print_setup(&setup, paths);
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
                        cancel.store(true, Ordering::Relaxed);
                        let _ = rt.block_on(rpc_cancel(paths, "tts.response"));
                        println!("[idle] (cancelled)");
                        state = TuiState::Idle;
                    }
                    TuiState::Thinking { cancel, .. } => {
                        cancel.store(true, Ordering::Relaxed);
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
                        match rt.block_on(rpc_ptt_stop(paths, id, &setup.input_wav)) {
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
                                    let cancel = Arc::new(AtomicBool::new(false));
                                    spawn_asr_worker(
                                        setup.clone(),
                                        turn,
                                        setup.input_wav.clone(),
                                        event_tx.clone(),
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
                        cancel.store(true, Ordering::Relaxed);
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
                TurnEvent::AsrDone {
                    turn,
                    text,
                    elapsed_ms,
                } if current_turn == Some(turn) => {
                    println!("you: {text}  [asr {elapsed_ms:.0} ms]");
                    metrics.transcript = Some(text.clone());
                    metrics.asr_ms = elapsed_ms;
                    let cancel = if let TuiState::Thinking { cancel, .. } = &state {
                        cancel.clone()
                    } else {
                        Arc::new(AtomicBool::new(false))
                    };
                    if let TuiState::Thinking { turn_requested, .. } = &state {
                        let turn_requested = *turn_requested;
                        spawn_chat_worker(setup.clone(), turn, text, event_tx.clone());
                        state = TuiState::Thinking {
                            turn,
                            stage: "chat",
                            turn_requested,
                            cancel,
                        };
                    }
                }
                TurnEvent::AsrEmpty { turn } if current_turn == Some(turn) => {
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
                } if current_turn == Some(turn) => {
                    println!("companion: {text}");
                    metrics.reply = Some(text.clone());
                    metrics.chat_ms = elapsed_ms;
                    metrics.cost_usd = cost_usd;
                    metrics.input_tokens = input_tokens;
                    metrics.output_tokens = output_tokens;
                    metrics.session_id = session_id.clone();
                    let turn_requested = if let TuiState::Thinking { turn_requested, .. } = &state {
                        Some(*turn_requested)
                    } else {
                        None
                    };
                    let (phrases, gate, held) = phrases_for_reply(&setup, &text);
                    metrics.gate = gate;
                    if let Some(held) = held {
                        println!("  [held reply — not auto-spoken]\n{held}");
                    }
                    metrics.phrases = phrases.len();
                    if setup.mute || phrases.is_empty() {
                        println!("  [mute] no audio played");
                        state = TuiState::Idle;
                        print_metrics(&metrics);
                    } else {
                        println!("[speaking] ▸ {} phrase(s)", phrases.len());
                        playback_started = None;
                        appended_ms = 0;
                        tts_done = false;
                        let cancel = Arc::new(AtomicBool::new(false));
                        spawn_tts_worker(
                            setup.clone(),
                            turn,
                            phrases,
                            event_tx.clone(),
                            cancel.clone(),
                        );
                        state = TuiState::Speaking {
                            turn,
                            turn_requested: turn_requested.unwrap_or_else(Instant::now),
                            cancel,
                        };
                    }
                }
                TurnEvent::AudioChunk {
                    turn,
                    file,
                    first_chunk_ms,
                } if current_turn == Some(turn) => {
                    if setup.mute {
                        continue;
                    }
                    if let TuiState::Speaking { turn_requested, .. } = &state {
                        let turn_requested = *turn_requested;
                        match rt.block_on(rpc_append_pcm(paths, &file)) {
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
                        if setup.mute || appended_ms == 0 {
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
                _ => {}
            }
        }
        // Finish the turn once TTS is done and appended audio has played out.
        if let TuiState::Speaking { .. } = &state {
            if setup.mute {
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
    setup: &Arc<TalkSetup>,
    paths: &RuntimePaths,
    file: Option<&PathBuf>,
    text: Option<&String>,
    json: bool,
) -> Result<(), String> {
    let started = Instant::now();
    let mut metrics = TurnMetrics {
        turn: 1,
        ..Default::default()
    };
    let transcript = if let Some(text) = text {
        text.clone()
    } else {
        let wav = file.ok_or_else(|| "missing --once-file".to_owned())?;
        let transcription = setup
            .asr_client
            .transcribe_file(
                wav,
                &setup.asr_deployment,
                setup.asr_language.as_deref(),
                None,
            )
            .map_err(|err| format!("asr: {err}"))?;
        metrics.asr_ms = transcription.elapsed_ms;
        transcription.text.trim().to_owned()
    };
    metrics.transcript = Some(transcript.clone());
    if transcript.is_empty() {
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
    if !json {
        if text.is_none() {
            println!("you: {transcript}  [asr {:.0} ms]", metrics.asr_ms);
        } else {
            println!("you: {transcript}");
        }
    }
    let reply = setup
        .opencode
        .chat(&transcript)
        .map_err(|err| format!("chat: {err}"))?;
    metrics.chat_ms = reply.elapsed_ms;
    metrics.cost_usd = reply.cost_usd;
    metrics.input_tokens = reply.input_tokens;
    metrics.output_tokens = reply.output_tokens;
    metrics.session_id = reply.session_id.clone();
    metrics.reply = Some(reply.text.clone());
    if !json {
        println!("companion: {}", reply.text);
    }
    let (phrases, gate, held) = phrases_for_reply(setup, &reply.text);
    metrics.gate = gate;
    if let Some(held) = held {
        if !json {
            println!("  [held reply — not auto-spoken]\n{held}");
        }
    }
    metrics.phrases = phrases.len();
    if setup.mute || phrases.is_empty() {
        metrics.playback_ms = Some(0.0);
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&metrics).map_err(|e| e.to_string())?
            );
        } else {
            print_metrics(&metrics);
        }
        return Ok(());
    }
    let (event_tx, event_rx) = mpsc::channel::<TurnEvent>();
    let cancel = Arc::new(AtomicBool::new(false));
    spawn_tts_worker(setup.clone(), 1, phrases, event_tx, cancel.clone());
    let mut playback_started: Option<Instant> = None;
    let mut appended_ms: u64 = 0;
    loop {
        let event = event_rx
            .recv_timeout(Duration::from_secs(180))
            .map_err(|_| "timed out waiting for TTS".to_owned())?;
        match event {
            TurnEvent::AudioChunk {
                file,
                first_chunk_ms,
                ..
            } => {
                if let Some(ms) = first_chunk_ms {
                    metrics.tts_ttfa_ms = Some(ms);
                }
                let result = rt.block_on(rpc_append_pcm(paths, &file))?;
                if playback_started.is_none() {
                    playback_started = Some(Instant::now());
                    metrics.end_to_first_audio_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                }
                appended_ms += result.duration_ms;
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
                break;
            }
            TurnEvent::Error { stage, message, .. } => {
                return Err(format!("{stage}: {message}"));
            }
            _ => {}
        }
    }
    let _ = cancel;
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
