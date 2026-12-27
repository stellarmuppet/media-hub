//! Shared voice turn pipeline used by the CLI `talk` TUI and the web surface.
//!
//! The pipeline owns the POC voice loop stages: utterance ASR (Granite via
//! Loom), chat (OpenCode/OpenRouter session or future Loom chat), the
//! bounded-reply gate and phrase chunker, and streaming TTS (Qwen3-TTS via
//! Loom). It is deliberately synchronous and callback/event based so callers
//! can run turns on their own worker thread without blocking an async runtime.
//!
//! Per-conversation state (persistent chat session id + in-memory history)
//! lives on `VoicePipeline`; every web connection or CLI talk session owns
//! one instance.

use media_hub_models::opencode::{OpenCodeChat, OpenCodeConfig};
use media_hub_models::speech::{gate_reply, split_phrases, GateDecision};
use media_hub_models::{LoomClient, RoleRegistry, SpeechRequest, SpeechStreamResult};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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

/// Reply gate/chunking and playback policy settings.
#[derive(Debug, Clone)]
pub struct SpeechSettings {
    pub chars_per_second: f64,
    pub max_auto_speak_chars: usize,
    pub max_auto_speak_estimate_ms: u64,
    pub max_phrase_chars: usize,
    pub gate_enabled: bool,
    pub mute: bool,
}

impl Default for SpeechSettings {
    fn default() -> Self {
        Self {
            chars_per_second: 15.0,
            max_auto_speak_chars: 600,
            max_auto_speak_estimate_ms: 20_000,
            max_phrase_chars: 240,
            gate_enabled: true,
            mute: false,
        }
    }
}

/// Per-call overrides for [`VoicePipeline::from_registry`] (CLI flags or
/// default web options).
#[derive(Debug, Clone)]
pub struct VoiceOptions {
    pub asr_role: String,
    pub tts_role: String,
    pub language: Option<String>,
    pub voice: Option<String>,
    pub instructions: Option<String>,
    pub seed: Option<u64>,
    pub chat_model: Option<String>,
    pub chat_workspace: Option<PathBuf>,
    pub chat_session: Option<String>,
    pub chat_agent: Option<String>,
    pub chat_binary: Option<String>,
    pub persona_source: Option<PathBuf>,
}

impl Default for VoiceOptions {
    fn default() -> Self {
        Self {
            asr_role: "asr".to_owned(),
            tts_role: "tts".to_owned(),
            language: None,
            voice: None,
            instructions: None,
            seed: None,
            chat_model: None,
            chat_workspace: None,
            chat_session: None,
            chat_agent: None,
            chat_binary: None,
            persona_source: None,
        }
    }
}

/// Public description of the configured backends for diagnostics/printing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineInfo {
    pub asr_deployment: String,
    pub asr_endpoint: String,
    pub asr_language: Option<String>,
    pub tts_model: String,
    pub tts_endpoint: String,
    pub voice: Option<String>,
    pub instructions: Option<String>,
    pub seed: Option<u64>,
    pub chat_model: String,
    pub chat_workspace: String,
}

#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum PipelineError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("asr: {0}")]
    Asr(String),
    #[error("chat: {0}")]
    Chat(String),
    #[error("tts: {0}")]
    Tts(String),
}

impl PipelineError {
    pub fn stage(&self) -> &'static str {
        match self {
            Self::Config(_) => "config",
            Self::Asr(_) => "asr",
            Self::Chat(_) => "chat",
            Self::Tts(_) => "tts",
        }
    }

    pub fn raw_message(&self) -> &str {
        match self {
            Self::Config(message)
            | Self::Asr(message)
            | Self::Chat(message)
            | Self::Tts(message) => message,
        }
    }
}

/// Cheap cancellation handle shared with TTS workers (PTT interrupt/new turn).
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AsrResult {
    pub text: String,
    pub elapsed_ms: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChatResult {
    pub text: String,
    pub elapsed_ms: f64,
    pub cost_usd: Option<f64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub session_id: Option<String>,
}

pub trait AsrEngine: Send + Sync {
    /// Transcribe one complete WAV utterance.
    fn transcribe(&self, wav: &[u8], filename: &str) -> Result<AsrResult, String>;
}

pub trait ChatEngine: Send + Sync {
    /// Send one prompt in this conversation's persistent session.
    fn chat(&self, prompt: &str) -> Result<ChatResult, String>;

    /// Start a new conversation (forget the current session id).
    fn reset(&self);

    fn session_id(&self) -> Option<String>;
}

pub trait TtsEngine: Send + Sync {
    /// Stream PCM16LE 24 kHz mono for one phrase. `on_chunk` receives
    /// sample-aligned chunks; cancellation must stop reading promptly.
    fn speak(
        &self,
        request: &SpeechRequest,
        cancel: &CancelToken,
        on_chunk: &mut dyn FnMut(&[u8]),
    ) -> Result<SpeechStreamResult, String>;
}

/// Loom-backed ASR engine (`/v1/audio/transcriptions`).
#[derive(Debug, Clone)]
pub struct LoomAsr {
    client: LoomClient,
    deployment: String,
    language: Option<String>,
}

impl LoomAsr {
    pub fn new(client: LoomClient, deployment: String, language: Option<String>) -> Self {
        Self {
            client,
            deployment,
            language,
        }
    }
}

impl AsrEngine for LoomAsr {
    fn transcribe(&self, wav: &[u8], filename: &str) -> Result<AsrResult, String> {
        let result = self
            .client
            .transcribe_wav(
                wav,
                filename,
                &self.deployment,
                self.language.as_deref(),
                None,
            )
            .map_err(|err| err.to_string())?;
        Ok(AsrResult {
            text: result.text,
            elapsed_ms: result.elapsed_ms,
        })
    }
}

/// Loom-backed streaming TTS engine (`/v1/audio/speech`).
#[derive(Debug, Clone)]
pub struct LoomTts {
    client: LoomClient,
}

impl LoomTts {
    pub fn new(client: LoomClient) -> Self {
        Self { client }
    }
}

impl TtsEngine for LoomTts {
    fn speak(
        &self,
        request: &SpeechRequest,
        cancel: &CancelToken,
        on_chunk: &mut dyn FnMut(&[u8]),
    ) -> Result<SpeechStreamResult, String> {
        let flag = &cancel.flag;
        self.client
            .speak_stream_until(request, &mut |chunk| {
                if flag.load(Ordering::Relaxed) {
                    return false;
                }
                on_chunk(chunk);
                !flag.load(Ordering::Relaxed)
            })
            .map_err(|err| err.to_string())
    }
}

impl ChatEngine for OpenCodeChat {
    fn chat(&self, prompt: &str) -> Result<ChatResult, String> {
        let reply = OpenCodeChat::chat(self, prompt).map_err(|err| err.to_string())?;
        Ok(ChatResult {
            text: reply.text,
            elapsed_ms: reply.elapsed_ms,
            cost_usd: reply.cost_usd,
            input_tokens: reply.input_tokens,
            output_tokens: reply.output_tokens,
            session_id: reply.session_id,
        })
    }

    fn reset(&self) {
        self.set_session(None);
    }

    fn session_id(&self) -> Option<String> {
        OpenCodeChat::session_id(self)
    }
}

/// The bounded-reply gate + phrase plan for one companion reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreparedReply {
    /// Phrases to synthesize in order (the short offer when held).
    pub phrases: Vec<String>,
    /// Human-readable gate decision (`speak`, `speak (gate off)`, or
    /// `offer (<reason>)`).
    pub gate: String,
    /// Full reply when the gate held it instead of auto-speaking it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// Short spoken offer when held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<String>,
    /// Why the gate held the reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TurnTimings {
    #[serde(default)]
    pub record_ms: f64,
    #[serde(default)]
    pub asr_ms: f64,
    #[serde(default)]
    pub chat_ms: f64,
    #[serde(default)]
    pub tts_ttfa_ms: Option<f64>,
    #[serde(default)]
    pub end_to_first_audio_ms: Option<f64>,
    #[serde(default)]
    pub tts_total_ms: Option<f64>,
    #[serde(default)]
    pub playback_ms: Option<f64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub gate: Option<String>,
    #[serde(default)]
    pub phrases: usize,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Companion,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptSource {
    Asr,
    Text,
}

/// Multimodal attachment placeholder carried on conversation entries; the
/// attachment pipeline (`sw-0jb.5`) fills these fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentRef {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
}

/// One turn message kept in in-memory conversation history.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationEntry {
    pub turn_id: u64,
    pub role: MessageRole,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TranscriptSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timings: Option<TurnTimings>,
    #[serde(default)]
    pub attachments: Vec<AttachmentRef>,
    pub created_unix_ms: u64,
}

/// Events emitted by `VoicePipeline::run_turn_*` (blocking callback; callers
/// forward them to their UI/channel).
#[derive(Debug, Clone)]
pub enum TurnEvent {
    Transcript {
        turn: u64,
        source: TranscriptSource,
        text: String,
        elapsed_ms: f64,
    },
    TranscriptEmpty {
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
        plan: PreparedReply,
    },
    AudioChunk {
        turn: u64,
        pcm: Vec<u8>,
        first_chunk_ms: Option<f64>,
    },
    TtsDone {
        turn: u64,
        total_ms: f64,
        first_chunk_ms: Option<f64>,
        phrases: usize,
        bytes: u64,
    },
    Error {
        turn: u64,
        stage: &'static str,
        message: String,
    },
    Cancelled {
        turn: u64,
    },
}

#[derive(Debug, Clone, Default)]
pub struct TurnSummary {
    pub turn: u64,
    pub transcript: Option<String>,
    pub reply: Option<String>,
    pub plan: Option<PreparedReply>,
    pub timings: TurnTimings,
    pub cancelled: bool,
    pub error: Option<String>,
}

/// Result of the TTS stage (`stream_tts`).
#[derive(Debug, Clone, Default)]
pub struct TtsStreamResult {
    pub total_ms: f64,
    pub first_chunk_ms: Option<f64>,
    pub phrases: usize,
    pub bytes: u64,
    pub cancelled: bool,
}

/// Shared voice pipeline with per-conversation history and chat session.
pub struct VoicePipeline {
    asr: Arc<dyn AsrEngine>,
    chat: Arc<dyn ChatEngine>,
    tts: Arc<dyn TtsEngine>,
    settings: SpeechSettings,
    info: PipelineInfo,
    history: Mutex<Vec<ConversationEntry>>,
}

impl VoicePipeline {
    /// Construct from explicit engines (tests, custom deployments).
    pub fn new(
        asr: Arc<dyn AsrEngine>,
        chat: Arc<dyn ChatEngine>,
        tts: Arc<dyn TtsEngine>,
        settings: SpeechSettings,
    ) -> Self {
        Self {
            asr,
            chat,
            tts,
            settings,
            info: PipelineInfo::default(),
            history: Mutex::new(Vec::new()),
        }
    }

    /// Construct the standard Loom + OpenCode/OpenRouter pipeline from the
    /// role registry, speech settings, and overrides.
    pub fn from_registry(
        registry: &RoleRegistry,
        settings: SpeechSettings,
        options: VoiceOptions,
        state_dir: &Path,
    ) -> Result<Self, PipelineError> {
        let asr_binding = registry
            .binding(&options.asr_role)
            .ok_or_else(|| {
                PipelineError::Config(format!(
                    "no model role '{}' configured; add [models.roles.{}] (Granite endpoint) to config.toml",
                    options.asr_role, options.asr_role
                ))
            })?
            .clone();
        let asr_client = registry.client_for(&options.asr_role).map_err(|err| {
            PipelineError::Config(format!("ASR role '{}': {err}", options.asr_role))
        })?;
        let tts_binding = registry
            .binding(&options.tts_role)
            .ok_or_else(|| {
                PipelineError::Config(format!(
                    "no model role '{}' configured; add [models.roles.{}] (Qwen3-TTS endpoint) to config.toml",
                    options.tts_role, options.tts_role
                ))
            })?
            .clone();
        let tts_client = registry.client_for(&options.tts_role).map_err(|err| {
            PipelineError::Config(format!("TTS role '{}': {err}", options.tts_role))
        })?;

        let chat_binding = registry.binding("chat");
        let chat_option = |key: &str| -> Option<String> {
            chat_binding
                .and_then(|binding| binding.option_str(key))
                .map(str::to_owned)
        };
        let chat_model = options
            .chat_model
            .clone()
            .or_else(|| chat_option("model"))
            .unwrap_or_else(|| DEFAULT_CHAT_MODEL.to_owned());
        let workspace = options
            .chat_workspace
            .clone()
            .or_else(|| chat_option("workspace").map(PathBuf::from))
            .unwrap_or_else(|| state_dir.join("companion"));
        fs::create_dir_all(&workspace).map_err(|err| {
            PipelineError::Config(format!(
                "create chat workspace {}: {err}",
                workspace.display()
            ))
        })?;
        let agents_path = workspace.join("AGENTS.md");
        if let Some(persona) = &options.persona_source {
            let text = fs::read_to_string(persona).map_err(|err| {
                PipelineError::Config(format!("read persona {}: {err}", persona.display()))
            })?;
            fs::write(&agents_path, text).map_err(|err| {
                PipelineError::Config(format!("write {}: {err}", agents_path.display()))
            })?;
        } else if !agents_path.exists() {
            fs::write(&agents_path, DEFAULT_PERSONA_AGENTS_MD).map_err(|err| {
                PipelineError::Config(format!("write {}: {err}", agents_path.display()))
            })?;
        }

        let mut opencode_config = OpenCodeConfig::new(workspace.clone());
        opencode_config.binary = options
            .chat_binary
            .clone()
            .or_else(|| chat_option("binary"))
            .unwrap_or_else(|| "opencode".to_owned());
        opencode_config.model = Some(chat_model.clone());
        opencode_config.agent = options.chat_agent.clone().or_else(|| chat_option("agent"));
        opencode_config.session = options
            .chat_session
            .clone()
            .or_else(|| chat_option("session"));
        opencode_config.timeout = Duration::from_secs(120);

        let asr_deployment = asr_binding.deployment.clone();
        let asr_language = options
            .language
            .clone()
            .or_else(|| asr_binding.option_str("language").map(str::to_owned));
        let tts_model = tts_binding.deployment.clone();
        let voice = options
            .voice
            .clone()
            .or_else(|| tts_binding.option_str("voice").map(str::to_owned));
        let instructions = options
            .instructions
            .clone()
            .or_else(|| tts_binding.option_str("instructions").map(str::to_owned));
        let seed = options.seed.or_else(|| tts_binding.option_u64("seed"));

        let info = PipelineInfo {
            asr_deployment: asr_deployment.clone(),
            asr_endpoint: asr_client.endpoint(),
            asr_language: asr_language.clone(),
            tts_model: tts_model.clone(),
            tts_endpoint: tts_client.endpoint(),
            voice: voice.clone(),
            instructions: instructions.clone(),
            seed,
            chat_model: chat_model.clone(),
            chat_workspace: workspace.display().to_string(),
        };
        let asr = Arc::new(LoomAsr::new(asr_client, asr_deployment, asr_language));
        let tts = Arc::new(LoomTts::new(tts_client));
        let chat = Arc::new(OpenCodeChat::new(opencode_config));
        let mut pipeline = Self::new(asr, chat, tts, settings);
        pipeline.info = info;
        Ok(pipeline)
    }

    pub fn info(&self) -> &PipelineInfo {
        &self.info
    }

    pub fn settings(&self) -> &SpeechSettings {
        &self.settings
    }

    pub fn history(&self) -> Vec<ConversationEntry> {
        self.history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn session_id(&self) -> Option<String> {
        self.chat.session_id()
    }

    /// Reset conversation state (new OpenCode session + cleared history).
    pub fn reset(&self) {
        self.chat.reset();
        self.history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    pub fn transcribe_wav(&self, wav: &[u8], filename: &str) -> Result<AsrResult, PipelineError> {
        let result = self
            .asr
            .transcribe(wav, filename)
            .map_err(PipelineError::Asr)?;
        Ok(AsrResult {
            text: result.text.trim().to_owned(),
            elapsed_ms: result.elapsed_ms,
        })
    }

    pub fn chat(&self, prompt: &str) -> Result<ChatResult, PipelineError> {
        let mut result = self.chat.chat(prompt).map_err(PipelineError::Chat)?;
        result.text = result.text.trim().to_owned();
        if result.text.is_empty() {
            return Err(PipelineError::Chat(
                "companion returned an empty reply".to_owned(),
            ));
        }
        Ok(result)
    }

    /// Apply the bounded-reply gate and phrase chunker to a reply.
    pub fn prepare_reply(&self, text: &str) -> PreparedReply {
        if !self.settings.gate_enabled {
            return PreparedReply {
                phrases: split_phrases(text, self.settings.max_phrase_chars),
                gate: "speak (gate off)".to_owned(),
                held: None,
                offer: None,
                reason: None,
            };
        }
        match gate_reply(
            text,
            self.settings.max_auto_speak_chars,
            self.settings.max_auto_speak_estimate_ms,
            self.settings.chars_per_second,
        ) {
            GateDecision::Speak { text } => PreparedReply {
                phrases: split_phrases(&text, self.settings.max_phrase_chars),
                gate: "speak".to_owned(),
                held: None,
                offer: None,
                reason: None,
            },
            GateDecision::Offer {
                offer,
                full_text,
                reason,
                ..
            } => PreparedReply {
                phrases: split_phrases(&offer, self.settings.max_phrase_chars),
                gate: format!("offer ({reason})"),
                held: Some(full_text),
                offer: Some(offer),
                reason: Some(reason),
            },
        }
    }

    /// Stream TTS for a prepared phrase list. On cancellation, stops reading
    /// the Loom response and returns promptly with `cancelled = true`.
    pub fn stream_tts(
        &self,
        phrases: &[String],
        cancel: &CancelToken,
        on_chunk: &mut dyn FnMut(&[u8], Option<f64>),
    ) -> Result<TtsStreamResult, PipelineError> {
        if self.settings.mute || phrases.is_empty() {
            return Ok(TtsStreamResult {
                total_ms: 0.0,
                first_chunk_ms: None,
                phrases: 0,
                bytes: 0,
                cancelled: false,
            });
        }
        let started = Instant::now();
        let mut first_chunk_ms: Option<f64> = None;
        let mut bytes = 0u64;
        let mut phrases_done = 0usize;
        for phrase in phrases {
            if cancel.is_cancelled() {
                break;
            }
            let request = SpeechRequest {
                model: self.info.tts_model.clone(),
                input: phrase.clone(),
                voice: self.info.voice.clone(),
                instructions: self.info.instructions.clone(),
                seed: self.info.seed,
                speed: None,
            };
            let mut on_chunk_cb = |chunk: &[u8]| {
                if first_chunk_ms.is_none() {
                    first_chunk_ms = Some(started.elapsed().as_secs_f64() * 1000.0);
                }
                bytes += chunk.len() as u64;
                on_chunk(chunk, first_chunk_ms);
            };
            self.tts
                .speak(&request, cancel, &mut on_chunk_cb)
                .map_err(PipelineError::Tts)?;
            if cancel.is_cancelled() {
                break;
            }
            phrases_done += 1;
        }
        Ok(TtsStreamResult {
            total_ms: started.elapsed().as_secs_f64() * 1000.0,
            first_chunk_ms,
            phrases: phrases_done,
            bytes,
            cancelled: cancel.is_cancelled(),
        })
    }

    /// Run a full typed-text turn (user bubble -> chat -> gate -> TTS).
    pub fn run_turn_text(
        &self,
        turn: u64,
        text: &str,
        cancel: &CancelToken,
        emit: &mut dyn FnMut(TurnEvent),
    ) -> TurnSummary {
        self.run_turn(turn, TurnInput::Text(text), cancel, emit)
    }

    /// Run a full voice turn from a WAV utterance (ASR -> chat -> gate -> TTS).
    pub fn run_turn_wav(
        &self,
        turn: u64,
        wav: &[u8],
        filename: &str,
        cancel: &CancelToken,
        emit: &mut dyn FnMut(TurnEvent),
    ) -> TurnSummary {
        self.run_turn(turn, TurnInput::Wav { wav, filename }, cancel, emit)
    }

    fn run_turn(
        &self,
        turn: u64,
        input: TurnInput<'_>,
        cancel: &CancelToken,
        emit: &mut dyn FnMut(TurnEvent),
    ) -> TurnSummary {
        let mut summary = TurnSummary {
            turn,
            ..Default::default()
        };
        if cancel.is_cancelled() {
            summary.cancelled = true;
            emit(TurnEvent::Cancelled { turn });
            return summary;
        }
        let (transcript, source, asr_ms) = match input {
            TurnInput::Text(text) => {
                let text = text.trim().to_owned();
                summary.timings.asr_ms = 0.0;
                (text, TranscriptSource::Text, 0.0)
            }
            TurnInput::Wav { wav, filename } => match self.transcribe_wav(wav, filename) {
                Ok(result) => (result.text, TranscriptSource::Asr, result.elapsed_ms),
                Err(err) => {
                    let message = err.raw_message().to_owned();
                    summary.error = Some(format!("asr: {message}"));
                    emit(TurnEvent::Error {
                        turn,
                        stage: "asr",
                        message,
                    });
                    return summary;
                }
            },
        };
        summary.transcript = Some(transcript.clone());
        summary.timings.asr_ms = asr_ms;
        if transcript.is_empty() {
            emit(TurnEvent::TranscriptEmpty { turn });
            return summary;
        }
        self.record_user(turn, &transcript, source);
        emit(TurnEvent::Transcript {
            turn,
            source,
            text: transcript.clone(),
            elapsed_ms: asr_ms,
        });
        if cancel.is_cancelled() {
            summary.cancelled = true;
            emit(TurnEvent::Cancelled { turn });
            return summary;
        }

        let reply = match self.chat(&transcript) {
            Ok(reply) => reply,
            Err(err) => {
                let stage = err.stage();
                let message = err.raw_message().to_owned();
                summary.error = Some(format!("{stage}: {message}"));
                emit(TurnEvent::Error {
                    turn,
                    stage,
                    message,
                });
                return summary;
            }
        };
        if cancel.is_cancelled() {
            summary.cancelled = true;
            emit(TurnEvent::Cancelled { turn });
            return summary;
        }
        let plan = self.prepare_reply(&reply.text);
        summary.reply = Some(reply.text.clone());
        summary.plan = Some(plan.clone());
        summary.timings.chat_ms = reply.elapsed_ms;
        summary.timings.cost_usd = reply.cost_usd;
        summary.timings.input_tokens = reply.input_tokens;
        summary.timings.output_tokens = reply.output_tokens;
        summary.timings.gate = Some(plan.gate.clone());
        summary.timings.phrases = plan.phrases.len();
        summary.timings.session_id = reply.session_id.clone();
        self.record_companion(turn, &reply.text, &summary.timings);
        emit(TurnEvent::Reply {
            turn,
            text: reply.text,
            elapsed_ms: reply.elapsed_ms,
            cost_usd: reply.cost_usd,
            input_tokens: reply.input_tokens,
            output_tokens: reply.output_tokens,
            session_id: reply.session_id,
            plan: plan.clone(),
        });

        if self.settings.mute || plan.phrases.is_empty() {
            emit(TurnEvent::TtsDone {
                turn,
                total_ms: 0.0,
                first_chunk_ms: None,
                phrases: plan.phrases.len(),
                bytes: 0,
            });
            return summary;
        }
        let mut on_chunk = |pcm: &[u8], first_chunk_ms: Option<f64>| {
            emit(TurnEvent::AudioChunk {
                turn,
                pcm: pcm.to_vec(),
                first_chunk_ms,
            });
        };
        let tts_result = match self.stream_tts(&plan.phrases, cancel, &mut on_chunk) {
            Ok(result) => result,
            Err(err) => {
                let message = err.raw_message().to_owned();
                summary.error = Some(format!("tts: {message}"));
                emit(TurnEvent::Error {
                    turn,
                    stage: "tts",
                    message,
                });
                return summary;
            }
        };
        summary.timings.tts_ttfa_ms = tts_result.first_chunk_ms;
        summary.timings.tts_total_ms = Some(tts_result.total_ms);
        summary.timings.phrases = tts_result.phrases;
        self.update_companion_timings(turn, &summary.timings);
        if tts_result.cancelled {
            summary.cancelled = true;
            emit(TurnEvent::Cancelled { turn });
            return summary;
        }
        emit(TurnEvent::TtsDone {
            turn,
            total_ms: tts_result.total_ms,
            first_chunk_ms: tts_result.first_chunk_ms,
            phrases: tts_result.phrases,
            bytes: tts_result.bytes,
        });
        summary
    }

    fn record_user(&self, turn: u64, text: &str, source: TranscriptSource) {
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        history.push(ConversationEntry {
            turn_id: turn,
            role: MessageRole::User,
            text: text.to_owned(),
            source: Some(source),
            timings: None,
            attachments: Vec::new(),
            created_unix_ms: now_unix_ms(),
        });
    }

    fn record_companion(&self, turn: u64, text: &str, timings: &TurnTimings) {
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        history.push(ConversationEntry {
            turn_id: turn,
            role: MessageRole::Companion,
            text: text.to_owned(),
            source: None,
            timings: Some(timings.clone()),
            attachments: Vec::new(),
            created_unix_ms: now_unix_ms(),
        });
    }

    fn update_companion_timings(&self, turn: u64, timings: &TurnTimings) {
        let mut history = self
            .history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = history
            .iter_mut()
            .rev()
            .find(|entry| entry.turn_id == turn && entry.role == MessageRole::Companion)
        {
            entry.timings = Some(timings.clone());
        }
    }
}

enum TurnInput<'a> {
    Text(&'a str),
    Wav { wav: &'a [u8], filename: &'a str },
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
