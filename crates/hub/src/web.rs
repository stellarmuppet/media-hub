//! Daemon wiring for the web surface: per-connection voice pipeline factory
//! and event-log integration for `media-hub-web`.

use crate::config::Config;
use crate::models::registry_from_config;
use crate::paths::RuntimePaths;
use crate::service::Service;
use media_hub_models::RoleRegistry;
use media_hub_protocol::SessionId;
use media_hub_voice::{SpeechSettings, VoiceOptions, VoicePipeline};
use media_hub_web::{AttachmentStore, EventSink, PipelineFactory, WebConfig, WebRuntime};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

struct ConfigPipelineFactory {
    registry: RoleRegistry,
    speech: SpeechSettings,
    state_dir: PathBuf,
}

impl PipelineFactory for ConfigPipelineFactory {
    fn create(&self) -> Result<Arc<VoicePipeline>, String> {
        VoicePipeline::from_registry(
            &self.registry,
            self.speech.clone(),
            VoiceOptions::default(),
            &self.state_dir,
        )
        .map(Arc::new)
        .map_err(|err| err.to_string())
    }
}

impl EventSink for Service {
    fn record(&self, kind: &str, session_id: Option<&str>, payload: Value) {
        self.record_event(kind, None, session_id.map(SessionId::new), payload);
    }
}

/// Build the web runtime for one daemon instance (one shared pipeline factory;
/// each new connection creates its own conversation pipeline).
pub fn runtime_for(
    service: &Arc<Service>,
    config: &Config,
    paths: &RuntimePaths,
    web_config: &WebConfig,
) -> Arc<WebRuntime> {
    let registry = registry_from_config(config);
    let speech = SpeechSettings {
        chars_per_second: config.speech.chars_per_second,
        max_auto_speak_chars: config.speech.max_auto_speak_chars,
        max_auto_speak_estimate_ms: config.speech.max_auto_speak_estimate_ms,
        max_phrase_chars: config.speech.max_phrase_chars,
        gate_enabled: true,
        mute: false,
    };
    let factory = Arc::new(ConfigPipelineFactory {
        registry,
        speech,
        state_dir: paths.state_dir.clone(),
    });
    let events: Arc<dyn EventSink> = service.clone();
    let attachments = Arc::new(AttachmentStore::new(paths.state_dir.join("attachments")));
    let mut runtime = WebRuntime::new(web_config.clone(), factory, Some(events))
        .with_attachment_store(attachments)
        .with_companion_name("Companion");
    match crate::models::stream_asr_config(config) {
        Ok(Some(stream_asr)) => {
            runtime = runtime.with_stream_asr(stream_asr);
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(%err, "ignoring invalid asr_stream role configuration");
        }
    }
    Arc::new(runtime)
}
