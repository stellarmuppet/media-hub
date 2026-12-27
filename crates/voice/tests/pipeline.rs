//! Pipeline/session tests with injected fake ASR/chat/TTS engines.

use media_hub_models::roles::{RoleBinding, RoleRegistry};
use media_hub_models::{SpeechRequest, SpeechStreamResult};
use media_hub_voice::{
    AsrEngine, AsrResult, CancelToken, ChatEngine, ChatResult, MessageRole, SpeechSettings,
    TranscriptSource, TtsEngine, TurnEvent, VoiceOptions, VoicePipeline,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

struct FakeAsr {
    text: Mutex<String>,
    elapsed_ms: f64,
}

impl FakeAsr {
    fn new(text: &str) -> Self {
        Self {
            text: Mutex::new(text.to_owned()),
            elapsed_ms: 12.5,
        }
    }
}

impl AsrEngine for FakeAsr {
    fn transcribe(&self, _wav: &[u8], _filename: &str) -> Result<AsrResult, String> {
        Ok(AsrResult {
            text: self.text.lock().unwrap().clone(),
            elapsed_ms: self.elapsed_ms,
        })
    }
}

struct FakeChat {
    replies: Mutex<Vec<String>>,
    prompts: Mutex<Vec<String>>,
    session: Mutex<Option<String>>,
    generation: AtomicUsize,
    resets: AtomicUsize,
    cost_usd: Option<f64>,
}

impl FakeChat {
    fn new(replies: &[&str]) -> Self {
        Self {
            replies: Mutex::new(replies.iter().map(|r| (*r).to_owned()).collect()),
            prompts: Mutex::new(Vec::new()),
            session: Mutex::new(None),
            generation: AtomicUsize::new(1),
            resets: AtomicUsize::new(0),
            cost_usd: Some(0.0012),
        }
    }
}

impl ChatEngine for FakeChat {
    fn chat(&self, prompt: &str) -> Result<ChatResult, String> {
        self.prompts.lock().unwrap().push(prompt.to_owned());
        let text = {
            let mut replies = self.replies.lock().unwrap();
            if replies.is_empty() {
                "queued reply".to_owned()
            } else {
                replies.remove(0)
            }
        };
        let session_id = {
            let mut session = self.session.lock().unwrap();
            let id = session
                .get_or_insert_with(|| format!("ses-{}", self.generation.load(Ordering::SeqCst)));
            id.clone()
        };
        Ok(ChatResult {
            text,
            elapsed_ms: 77.0,
            cost_usd: self.cost_usd,
            input_tokens: Some(11),
            output_tokens: Some(7),
            session_id: Some(session_id),
        })
    }

    fn reset(&self) {
        self.resets.fetch_add(1, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        *self.session.lock().unwrap() = None;
    }

    fn session_id(&self) -> Option<String> {
        self.session.lock().unwrap().clone()
    }
}

struct FakeTts {
    calls: Mutex<Vec<String>>,
    chunks: Vec<Vec<u8>>,
    cancel_after_first: bool,
}

impl FakeTts {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            chunks: vec![vec![1, 2, 3, 4], vec![5, 6]],
            cancel_after_first: false,
        }
    }

    fn cancelling() -> Self {
        Self {
            cancel_after_first: true,
            ..Self::new()
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl TtsEngine for FakeTts {
    fn speak(
        &self,
        request: &SpeechRequest,
        cancel: &CancelToken,
        on_chunk: &mut dyn FnMut(&[u8]),
    ) -> Result<SpeechStreamResult, String> {
        self.calls.lock().unwrap().push(request.input.clone());
        let mut bytes = 0u64;
        for (index, chunk) in self.chunks.iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            bytes += chunk.len() as u64;
            on_chunk(chunk);
            if self.cancel_after_first && index == 0 {
                cancel.cancel();
            }
        }
        Ok(SpeechStreamResult {
            first_chunk_ms: 5.0,
            total_ms: 9.0,
            bytes,
            chunks: self.chunks.len(),
        })
    }
}

fn collect_events(
    pipeline: &VoicePipeline,
    turn: u64,
    input: TurnInput,
) -> (media_hub_voice::TurnSummary, Vec<TurnEvent>) {
    let mut events = Vec::new();
    let cancel = CancelToken::new();
    let summary = match input {
        TurnInput::Text(text) => {
            pipeline.run_turn_text(turn, text, &cancel, &mut |event| events.push(event))
        }
        TurnInput::Wav(wav) => {
            pipeline.run_turn_wav(turn, wav, "utterance.wav", &cancel, &mut |event| {
                events.push(event)
            })
        }
    };
    (summary, events)
}

enum TurnInput<'a> {
    Text(&'a str),
    Wav(&'a [u8]),
}

fn pipeline_with_fakes(
    asr: Arc<FakeAsr>,
    chat: Arc<FakeChat>,
    tts: Arc<FakeTts>,
) -> Arc<VoicePipeline> {
    Arc::new(VoicePipeline::new(
        asr,
        chat,
        tts,
        SpeechSettings::default(),
    ))
}

#[test]
fn multi_turn_history_session_and_timings() {
    let asr = Arc::new(FakeAsr::new("spoken second turn"));
    let chat = Arc::new(FakeChat::new(&["Hi there.", "Still here."]));
    let tts = Arc::new(FakeTts::new());
    let pipeline = pipeline_with_fakes(asr.clone(), chat.clone(), tts.clone());

    let (first, events) = collect_events(&pipeline, 1, TurnInput::Text("hello"));
    assert!(!first.cancelled);
    assert_eq!(first.transcript.as_deref(), Some("hello"));
    assert_eq!(first.reply.as_deref(), Some("Hi there."));
    assert_eq!(first.timings.chat_ms, 77.0);
    assert_eq!(first.timings.cost_usd, Some(0.0012));
    assert_eq!(first.timings.input_tokens, Some(11));
    assert_eq!(first.timings.output_tokens, Some(7));
    assert_eq!(first.timings.gate.as_deref(), Some("speak"));
    assert_eq!(first.timings.phrases, 1);
    assert!(first.timings.tts_ttfa_ms.is_some());
    assert!(first.timings.tts_total_ms.unwrap() >= 0.0);
    assert_eq!(first.timings.session_id.as_deref(), Some("ses-1"));
    assert!(events.iter().any(|event| matches!(
        event,
        TurnEvent::Transcript {
            source: TranscriptSource::Text,
            text,
            ..
        } if text == "hello"
    )));
    assert!(events
        .iter()
        .any(|event| matches!(event, TurnEvent::Reply { text, .. } if text == "Hi there.")));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, TurnEvent::AudioChunk { .. }))
            .count(),
        2
    );
    assert!(events.iter().any(|event| matches!(
        event,
        TurnEvent::TtsDone {
            phrases: 1,
            bytes: 6,
            ..
        }
    )));

    let (second, _) = collect_events(&pipeline, 2, TurnInput::Wav(b"RIFFfake"));
    assert_eq!(second.transcript.as_deref(), Some("spoken second turn"));
    assert_eq!(second.timings.asr_ms, 12.5);
    assert_eq!(second.timings.session_id.as_deref(), Some("ses-1"));
    assert_eq!(second.reply.as_deref(), Some("Still here."));
    assert_eq!(
        chat.prompts.lock().unwrap().as_slice(),
        ["hello", "spoken second turn"]
    );
    assert_eq!(pipeline.session_id().as_deref(), Some("ses-1"));

    let history = pipeline.history();
    assert_eq!(history.len(), 4);
    assert_eq!(history[0].role, MessageRole::User);
    assert_eq!(history[0].text, "hello");
    assert_eq!(history[0].source, Some(TranscriptSource::Text));
    assert_eq!(history[1].role, MessageRole::Companion);
    assert_eq!(history[1].text, "Hi there.");
    assert!(history[1].timings.as_ref().unwrap().tts_total_ms.is_some());
    assert_eq!(history[2].role, MessageRole::User);
    assert_eq!(history[2].source, Some(TranscriptSource::Asr));
    assert_eq!(history[3].text, "Still here.");
    assert!(history.iter().all(|entry| entry.attachments.is_empty()));
}

#[test]
fn gate_holds_code_reply_and_speaks_offer() {
    let asr = Arc::new(FakeAsr::new(""));
    let full = "Sure:\n```rust\nfn main() {}\n```";
    let chat = Arc::new(FakeChat::new(&[full]));
    let tts = Arc::new(FakeTts::new());
    let pipeline = pipeline_with_fakes(asr, chat, tts.clone());

    let (summary, events) = collect_events(&pipeline, 1, TurnInput::Text("write code"));
    let plan = summary.plan.expect("plan");
    assert!(plan.gate.starts_with("offer ("), "{}", plan.gate);
    assert_eq!(plan.held.as_deref(), Some(full));
    assert!(plan
        .offer
        .as_deref()
        .unwrap()
        .contains("characters of text"));
    assert_eq!(plan.phrases.len(), 2);
    let calls = tts.calls();
    assert_eq!(calls, plan.phrases);
    assert!(calls.iter().all(|call| call != full));
    assert!(events.iter().any(|event| matches!(
        event,
        TurnEvent::Reply { plan, .. } if plan.held.as_deref() == Some(full)
    )));
}

#[test]
fn cancel_stops_tts_and_skips_chat_when_pre_cancelled() {
    let asr = Arc::new(FakeAsr::new(""));
    let chat = Arc::new(FakeChat::new(&["One. Two."]));
    let tts = Arc::new(FakeTts::cancelling());
    let pipeline = pipeline_with_fakes(asr, chat.clone(), tts.clone());

    let (summary, events) = collect_events(&pipeline, 1, TurnInput::Text("go"));
    assert!(summary.cancelled);
    assert!(!events
        .iter()
        .any(|event| matches!(event, TurnEvent::TtsDone { .. })));
    assert!(events
        .iter()
        .any(|event| matches!(event, TurnEvent::Cancelled { turn: 1 })));
    // The fake cancels after the first chunk of the first phrase, so the
    // second phrase is never synthesized and only one chunk is emitted.
    assert_eq!(tts.calls().len(), 1);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, TurnEvent::AudioChunk { .. }))
            .count(),
        1
    );

    let cancel = CancelToken::new();
    cancel.cancel();
    let mut events = Vec::new();
    let summary = pipeline.run_turn_text(1, "never", &cancel, &mut |event| events.push(event));
    assert!(summary.cancelled);
    assert_eq!(chat.prompts.lock().unwrap().len(), 1);
    assert_eq!(tts.calls().len(), 1);
    assert!(matches!(
        events.as_slice(),
        [TurnEvent::Cancelled { turn: 1 }]
    ));
}

#[test]
fn empty_transcript_ends_turn_without_chat_or_tts() {
    let asr = Arc::new(FakeAsr::new("   "));
    let chat = Arc::new(FakeChat::new(&["unused"]));
    let tts = Arc::new(FakeTts::new());
    let pipeline = pipeline_with_fakes(asr, chat.clone(), tts.clone());
    let (summary, events) = collect_events(&pipeline, 3, TurnInput::Wav(b"RIFF"));
    assert_eq!(summary.turn, 3);
    assert_eq!(summary.transcript.as_deref(), Some(""));
    assert!(summary.reply.is_none());
    assert!(chat.prompts.lock().unwrap().is_empty());
    assert!(tts.calls().is_empty());
    assert!(matches!(
        events.as_slice(),
        [TurnEvent::TranscriptEmpty { turn: 3 }]
    ));
    assert!(pipeline.history().is_empty());
}

#[test]
fn reset_clears_history_and_starts_new_chat_session() {
    let asr = Arc::new(FakeAsr::new(""));
    let chat = Arc::new(FakeChat::new(&["first", "second"]));
    let tts = Arc::new(FakeTts::new());
    let pipeline = pipeline_with_fakes(asr, chat.clone(), tts);

    let (_, _) = collect_events(&pipeline, 1, TurnInput::Text("one"));
    assert_eq!(pipeline.history().len(), 2);
    assert_eq!(pipeline.session_id().as_deref(), Some("ses-1"));

    pipeline.reset();
    assert_eq!(chat.resets.load(Ordering::SeqCst), 1);
    assert!(pipeline.history().is_empty());
    assert!(pipeline.session_id().is_none());

    let (_, _) = collect_events(&pipeline, 1, TurnInput::Text("two"));
    assert_eq!(pipeline.session_id().as_deref(), Some("ses-2"));
    assert_eq!(pipeline.history().len(), 2);
    assert_eq!(pipeline.history()[1].text, "second");
}

#[test]
fn from_registry_resolves_roles_persona_and_options() {
    let tmp = tempfile::tempdir().unwrap();
    let mut tts_options = BTreeMap::new();
    tts_options.insert("voice".to_owned(), serde_json::json!("ryan"));
    tts_options.insert("instructions".to_owned(), serde_json::json!("Dry."));
    tts_options.insert("seed".to_owned(), serde_json::json!(0));
    let mut chat_options = BTreeMap::new();
    chat_options.insert("adapter".to_owned(), serde_json::json!("opencode"));
    chat_options.insert("model".to_owned(), serde_json::json!("openrouter/test"));
    chat_options.insert("binary".to_owned(), serde_json::json!("true"));
    let mut asr_options = BTreeMap::new();
    asr_options.insert("language".to_owned(), serde_json::json!("English"));
    let registry = RoleRegistry::from_parts(
        Some("http://127.0.0.1:18084".to_owned()),
        vec![
            RoleBinding {
                role: "asr".to_owned(),
                deployment: "granite".to_owned(),
                preset: None,
                endpoint: None,
                options: asr_options,
            },
            RoleBinding {
                role: "tts".to_owned(),
                deployment: "qwen-tts".to_owned(),
                preset: Some("custom".to_owned()),
                endpoint: None,
                options: tts_options,
            },
            RoleBinding {
                role: "chat".to_owned(),
                deployment: "companion".to_owned(),
                preset: None,
                endpoint: None,
                options: chat_options,
            },
        ],
    );
    let pipeline = VoicePipeline::from_registry(
        &registry,
        SpeechSettings::default(),
        VoiceOptions::default(),
        tmp.path(),
    )
    .expect("pipeline");
    let info = pipeline.info();
    assert_eq!(info.asr_deployment, "granite");
    assert_eq!(info.asr_endpoint, "http://127.0.0.1:18084");
    assert_eq!(info.asr_language.as_deref(), Some("English"));
    assert_eq!(info.tts_model, "qwen-tts");
    assert_eq!(info.voice.as_deref(), Some("ryan"));
    assert_eq!(info.instructions.as_deref(), Some("Dry."));
    assert_eq!(info.seed, Some(0));
    assert_eq!(info.chat_model, "openrouter/test");
    assert!(std::path::Path::new(&info.chat_workspace)
        .join("AGENTS.md")
        .exists());

    // Persona override copies into the workspace.
    let persona = tmp.path().join("persona.md");
    std::fs::write(&persona, "custom persona").unwrap();
    let workspace = tmp.path().join("ws2");
    let options = VoiceOptions {
        chat_workspace: Some(workspace.clone()),
        persona_source: Some(persona),
        ..VoiceOptions::default()
    };
    let custom =
        VoicePipeline::from_registry(&registry, SpeechSettings::default(), options, tmp.path())
            .expect("custom pipeline");
    assert_eq!(
        std::fs::read_to_string(workspace.join("AGENTS.md")).unwrap(),
        "custom persona"
    );
    assert_eq!(
        custom.info().chat_workspace,
        workspace.display().to_string()
    );

    // Missing ASR role is a typed configuration error.
    let empty = RoleRegistry::default();
    let err = match VoicePipeline::from_registry(
        &empty,
        SpeechSettings::default(),
        VoiceOptions::default(),
        tmp.path(),
    ) {
        Ok(_) => panic!("missing asr role should fail"),
        Err(err) => err,
    };
    assert_eq!(err.stage(), "config");
    assert!(err.raw_message().contains("no model role 'asr'"));
}
