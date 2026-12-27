//! `config.toml` shape, defaults, loading, and validation (design §2.8).
//!
//! Unknown keys and invalid values are rejected so typos fail loudly.
//! Defaults encode the initial dealer's-choice values decided at design lock
//! (pre-roll 400 ms, conversation linger 20 s, wake phrase "muppet",
//! bounded-reply thresholds); they are expected to be tuned by feel.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub hub: HubSection,
    pub surfaces: Vec<SurfaceConfig>,
    pub audio: AudioSection,
    pub models: ModelsSection,
    pub decisions: DecisionsSection,
    pub activation: ActivationSection,
    pub speech: SpeechSection,
    pub agents: AgentsSection,
    pub policy: PolicySection,
    pub web: media_hub_web::WebConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HubSection {
    /// Control socket path (default: `$XDG_RUNTIME_DIR/media-hub/hub.sock`).
    pub socket_path: Option<PathBuf>,
    /// State/log directory (default: `$XDG_STATE_HOME/media-hub`).
    pub state_dir: Option<PathBuf>,
    /// Default tracing filter when `RUST_LOG` is unset.
    pub log_filter: Option<String>,
    /// Bounded in-memory event ring capacity.
    pub ring_capacity: usize,
}

impl Default for HubSection {
    fn default() -> Self {
        Self {
            socket_path: None,
            state_dir: None,
            log_filter: None,
            ring_capacity: 4096,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SurfaceConfig {
    pub id: String,
    pub kind: String,
    pub device: Option<String>,
    /// Per-surface denoise override (`None` = default).
    pub denoise: Option<bool>,
    /// Per-surface wake-word override; `"none"` disables hub wake word.
    pub wakeword: Option<String>,
}

impl Default for SurfaceConfig {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: "local".to_owned(),
            device: None,
            denoise: None,
            wakeword: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioSection {
    /// Audio backend: `auto` (PipeWire if reachable, else simulated),
    /// `pipewire`, or `simulated`.
    pub backend: String,
    pub default_source: Option<String>,
    pub default_sink: Option<String>,
    /// Virtual sink node name exported for content audio (M1/M5).
    pub content_sink: String,
    pub duck_rules: Vec<DuckRuleConfig>,
}

/// Initial duck rules matching design §2.3 examples: response ducks content
/// -12 dB, sfx ducks content -6 dB, both with 150 ms attack / 400 ms release.
pub fn default_duck_rules() -> Vec<DuckRuleConfig> {
    vec![
        DuckRuleConfig {
            id: Some("duck.response-content".to_owned()),
            when: "response".to_owned(),
            target: "content".to_owned(),
            db: -12.0,
            attack_ms: 150,
            release_ms: 400,
        },
        DuckRuleConfig {
            id: Some("duck.sfx-content".to_owned()),
            when: "sfx".to_owned(),
            target: "content".to_owned(),
            db: -6.0,
            attack_ms: 150,
            release_ms: 400,
        },
    ]
}

impl Default for AudioSection {
    fn default() -> Self {
        Self {
            backend: "auto".to_owned(),
            default_source: None,
            default_sink: None,
            content_sink: "media_hub.content".to_owned(),
            duck_rules: default_duck_rules(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DuckRuleConfig {
    /// Optional stable rule id; generated when unset.
    pub id: Option<String>,
    /// Stream class that triggers ducking, e.g. `"response"` or `"sfx"`.
    pub when: String,
    /// Target bus to duck, e.g. `"content"` or `"bus:content"`.
    pub target: String,
    pub db: f64,
    pub attack_ms: u64,
    pub release_ms: u64,
}

impl Default for DuckRuleConfig {
    fn default() -> Self {
        Self {
            id: None,
            when: String::new(),
            target: String::new(),
            db: -12.0,
            attack_ms: 150,
            release_ms: 400,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ModelsSection {
    /// Default Loom endpoint (e.g. `unix:/run/.../loom.sock` or
    /// `http://127.0.0.1:8080`). Roles may override it.
    pub endpoint: Option<String>,
    /// Role -> deployment binding (chat, decision, asr, tts, transcribe,
    /// optional turn/activity/wakeword).
    pub roles: BTreeMap<String, ModelRoleConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ModelRoleConfig {
    /// Loom deployment/model name for this role.
    pub deployment: String,
    pub preset: Option<String>,
    pub endpoint: Option<String>,
    /// Extra per-role options passed through to Loom requests.
    pub options: BTreeMap<String, toml::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DecisionsSection {
    /// Decision template thresholds, e.g. `turn_complete_high = 0.8`.
    pub thresholds: BTreeMap<String, f64>,
    /// Decision timeouts in milliseconds.
    pub timeouts_ms: BTreeMap<String, u64>,
}

impl Default for DecisionsSection {
    fn default() -> Self {
        Self {
            thresholds: BTreeMap::from([
                ("turn_complete_high".to_owned(), 0.8),
                ("turn_complete_low".to_owned(), 0.4),
            ]),
            timeouts_ms: BTreeMap::from([
                ("turn_complete_wait".to_owned(), 1_200),
                ("silence".to_owned(), 800),
                ("hard_max".to_owned(), 30_000),
            ]),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ActivationSection {
    /// `ptt` (M3 default) or `wake`/`window` when M4 lands.
    pub mode: String,
    /// Hub-side wake word phrase (D16). Model feasibility is checked in M4.
    pub wake_phrase: String,
    /// Conversation-window linger without speech before closing.
    pub window_linger_ms: u64,
    /// Pre-roll ring kept before detected speech onset.
    pub pre_roll_ms: u64,
}

impl Default for ActivationSection {
    fn default() -> Self {
        Self {
            mode: "ptt".to_owned(),
            wake_phrase: "muppet".to_owned(),
            window_linger_ms: 20_000,
            pre_roll_ms: 400,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpeechSection {
    /// Bounded spoken replies (D17/ADR-0005), initial defaults.
    pub chars_per_second: f64,
    pub max_auto_speak_chars: usize,
    pub max_auto_speak_estimate_ms: u64,
    pub max_turn_speech_ms: u64,
    pub max_phrase_chars: usize,
}

impl Default for SpeechSection {
    fn default() -> Self {
        Self {
            chars_per_second: 15.0,
            max_auto_speak_chars: 600,
            max_auto_speak_estimate_ms: 20_000,
            max_turn_speech_ms: 90_000,
            max_phrase_chars: 240,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct AgentsSection {
    /// Default external adapter, e.g. `"opencode"` (M5).
    pub default_adapter: Option<String>,
    /// Root directory for per-topic OpenCode workspaces (D18, M5).
    pub opencode_workspace_root: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicySection {
    /// Policy layer confirms privileged actions (voice is not an
    /// authenticator; §2.6).
    pub confirm_privileged: bool,
    /// Explicit allow-list of privileged actions that need confirmation.
    pub require_confirmation: Vec<String>,
    /// Raw audio retention is off unless a tap/recording is explicitly started.
    pub record_raw_audio: bool,
    /// Log retention in days; `None` = deferred (kept locally).
    pub retention_days: Option<u64>,
}

impl Default for PolicySection {
    fn default() -> Self {
        Self {
            confirm_privileged: true,
            require_confirmation: Vec::new(),
            record_raw_audio: false,
            retention_days: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config file not found: {}", .0.display())]
    NotFound(PathBuf),
    #[error("failed to read config {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config {}: {source}", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("invalid config: {0}")]
    Validation(String),
}

/// Result of loading config, including whether the file existed.
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub config: Config,
    pub exists: bool,
}

/// Validate semantic constraints beyond TOML parsing.
pub fn validate(config: &Config) -> Result<(), ConfigError> {
    let mut errors: Vec<String> = Vec::new();
    if config.hub.ring_capacity < 16 {
        errors.push("hub.ring_capacity must be >= 16".to_owned());
    }
    if config.activation.wake_phrase.trim().is_empty() {
        errors.push("activation.wake_phrase must not be empty".to_owned());
    }
    if config.activation.window_linger_ms == 0 {
        errors.push("activation.window_linger_ms must be > 0".to_owned());
    }
    if config.activation.pre_roll_ms > 5_000 {
        errors.push("activation.pre_roll_ms must be <= 5000".to_owned());
    }
    if !config.speech.chars_per_second.is_finite() || config.speech.chars_per_second <= 0.0 {
        errors.push("speech.chars_per_second must be a positive number".to_owned());
    }
    if config.speech.max_auto_speak_chars == 0 {
        errors.push("speech.max_auto_speak_chars must be > 0".to_owned());
    }
    if config.speech.max_auto_speak_estimate_ms == 0 {
        errors.push("speech.max_auto_speak_estimate_ms must be > 0".to_owned());
    }
    if config.speech.max_turn_speech_ms == 0 {
        errors.push("speech.max_turn_speech_ms must be > 0".to_owned());
    }
    if config.speech.max_phrase_chars == 0 {
        errors.push("speech.max_phrase_chars must be > 0".to_owned());
    }
    if config.audio.content_sink.trim().is_empty() {
        errors.push("audio.content_sink must not be empty".to_owned());
    }
    if !matches!(
        config.audio.backend.as_str(),
        "auto" | "pipewire" | "simulated"
    ) {
        errors.push("audio.backend must be one of auto, pipewire, simulated".to_owned());
    }
    let is_bus_target = |target: &str| -> bool {
        let t = target.trim();
        t == "interaction"
            || t == "content"
            || t == "master"
            || t.strip_prefix("bus:")
                .is_some_and(|rest| matches!(rest, "interaction" | "content" | "master"))
    };
    let mut duck_ids = BTreeSet::new();
    for (index, rule) in config.audio.duck_rules.iter().enumerate() {
        if !matches!(
            rule.when.trim().to_ascii_lowercase().as_str(),
            "response" | "sfx" | "content" | "announcement"
        ) {
            errors.push(format!(
                "audio.duck_rules[{index}].when must be one of response, sfx, content, announcement"
            ));
        }
        if !is_bus_target(&rule.target) {
            errors.push(format!(
                "audio.duck_rules[{index}].target must be a bus (interaction, content, master, or bus:<name>)"
            ));
        }
        if !rule.db.is_finite() || !(-80.0..=0.0).contains(&rule.db) {
            errors.push(format!(
                "audio.duck_rules[{index}].db must be within -80..=0 dB"
            ));
        }
        if rule.attack_ms > 60_000 || rule.release_ms > 60_000 {
            errors.push(format!(
                "audio.duck_rules[{index}].attack_ms/release_ms must be <= 60000"
            ));
        }
        if let Some(id) = &rule.id {
            let id = id.trim();
            if id.is_empty() || id.chars().any(char::is_whitespace) {
                errors.push(format!(
                    "audio.duck_rules[{index}].id must be non-empty without whitespace"
                ));
            } else if !duck_ids.insert(id.to_owned()) {
                errors.push(format!("duplicate audio duck rule id '{id}'"));
            }
        }
    }
    let mut surface_ids = BTreeSet::new();
    for (index, surface) in config.surfaces.iter().enumerate() {
        if surface.id.trim().is_empty() {
            errors.push(format!("surfaces[{index}].id must not be empty"));
        } else if !surface_ids.insert(surface.id.as_str()) {
            errors.push(format!("duplicate surface id '{}'", surface.id));
        }
    }
    for (role, binding) in &config.models.roles {
        if role.trim().is_empty() {
            errors.push("models.roles keys must not be empty".to_owned());
        }
        if binding.deployment.trim().is_empty() {
            errors.push(format!("models.roles.{role}.deployment must not be empty"));
        }
    }
    if let Err(err) = crate::models::stream_asr_config(config) {
        errors.push(err);
    }
    errors.extend(config.web.validation_errors());
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ConfigError::Validation(errors.join("; ")))
    }
}

/// Load `config.toml`. When the file is absent: use defaults (unless the path
/// came from an explicit `--config`, in which case return [`ConfigError::NotFound`]).
pub fn load_config(path: &Path, explicit: bool) -> Result<LoadedConfig, ConfigError> {
    if !path.exists() {
        if explicit {
            return Err(ConfigError::NotFound(path.to_path_buf()));
        }
        return Ok(LoadedConfig {
            config: Config::default(),
            exists: false,
        });
    }
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let config: Config = toml::from_str(&text).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source,
    })?;
    validate(&config)?;
    Ok(LoadedConfig {
        config,
        exists: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_encode_design_initial_values() {
        let config = Config::default();
        validate(&config).unwrap();
        assert_eq!(config.activation.wake_phrase, "muppet");
        assert_eq!(config.activation.pre_roll_ms, 400);
        assert_eq!(config.activation.window_linger_ms, 20_000);
        assert_eq!(config.speech.max_auto_speak_chars, 600);
        assert_eq!(config.speech.max_auto_speak_estimate_ms, 20_000);
        assert_eq!(config.speech.max_turn_speech_ms, 90_000);
        assert_eq!(config.audio.content_sink, "media_hub.content");
        assert_eq!(config.audio.backend, "auto");
        assert_eq!(config.audio.duck_rules.len(), 2);
        assert_eq!(config.audio.duck_rules[0].when, "response");
        assert_eq!(config.audio.duck_rules[0].db, -12.0);
        assert_eq!(config.audio.duck_rules[1].when, "sfx");
        assert_eq!(config.audio.duck_rules[1].db, -6.0);
        assert!(config.policy.confirm_privileged);
        assert!(!config.policy.record_raw_audio);
        assert!(config.policy.retention_days.is_none());
        assert!(!config.web.enabled);
        assert_eq!(config.web.listen, "127.0.0.1:8787");
        assert_eq!(config.web.surface_id, "web");
    }

    #[test]
    fn missing_default_config_uses_defaults_and_explicit_missing_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("config.toml");
        let loaded = load_config(&missing, false).unwrap();
        assert!(!loaded.exists);
        assert_eq!(loaded.config, Config::default());
        match load_config(&missing, true) {
            Err(ConfigError::NotFound(path)) => assert_eq!(path, missing),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn parses_toml_sections_and_role_bindings() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[hub]
ring_capacity = 128
log_filter = "debug"

[[surfaces]]
id = "headset"
kind = "local"
device = "Corsair VOID WIRELESS v2"
denoise = true

[audio]
content_sink = "media_hub.content"
[[audio.duck_rules]]
when = "response"
target = "content"
db = -12.0

[models]
endpoint = "unix:/run/user/1000/loom.sock"

[models.roles.asr]
deployment = "qwen3-asr-1.7b"
preset = "default"

[models.roles.chat]
deployment = "companion"

[activation]
wake_phrase = "muppet"

[agents]
default_adapter = "opencode"
opencode_workspace_root = "/home/stella/media-hub-ws/scratch/opencode"

[policy]
require_confirmation = ["submit_agent"]
"#,
        )
        .unwrap();
        let loaded = load_config(&path, true).unwrap();
        assert!(loaded.exists);
        let config = loaded.config;
        assert_eq!(config.hub.ring_capacity, 128);
        assert_eq!(config.hub.log_filter.as_deref(), Some("debug"));
        assert_eq!(config.surfaces.len(), 1);
        assert_eq!(config.surfaces[0].id, "headset");
        assert_eq!(config.surfaces[0].denoise, Some(true));
        assert_eq!(config.audio.duck_rules.len(), 1);
        assert_eq!(config.audio.duck_rules[0].db, -12.0);
        assert_eq!(
            config.models.endpoint.as_deref(),
            Some("unix:/run/user/1000/loom.sock")
        );
        assert_eq!(config.models.roles["asr"].deployment, "qwen3-asr-1.7b");
        assert_eq!(config.models.roles["chat"].deployment, "companion");
        assert_eq!(config.agents.default_adapter.as_deref(), Some("opencode"));
        assert_eq!(
            config.policy.require_confirmation,
            vec!["submit_agent".to_owned()]
        );
    }

    #[test]
    fn rejects_unknown_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(&path, "[hub]\nunknown_key = 1\n").unwrap();
        match load_config(&path, true) {
            Err(ConfigError::Parse { .. }) => {}
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn web_section_parses_and_validates_loopback() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[web]
enabled = true
listen = "127.0.0.1:8790"
surface_id = "phone"
max_input_bytes = 96000
max_attachment_bytes = 1048576
"#,
        )
        .unwrap();
        let loaded = load_config(&path, true).unwrap();
        assert!(loaded.config.web.enabled);
        assert_eq!(loaded.config.web.listen, "127.0.0.1:8790");
        assert_eq!(loaded.config.web.surface_id, "phone");
        assert_eq!(loaded.config.web.max_input_bytes, 96_000);
        assert_eq!(loaded.config.web.max_attachment_bytes, 1_048_576);

        std::fs::write(&path, "[web]\nlisten = \"0.0.0.0:8787\"\n").unwrap();
        match load_config(&path, true) {
            Err(ConfigError::Validation(message)) => {
                assert!(message.contains("loopback"), "{message}")
            }
            other => panic!("unexpected: {other:?}"),
        }
        std::fs::write(&path, "[web]\nunknown_key = 1\n").unwrap();
        assert!(matches!(
            load_config(&path, true),
            Err(ConfigError::Parse { .. })
        ));
    }

    #[test]
    fn asr_stream_role_requires_ws_endpoint_and_valid_policy() {
        let mut config = Config::default();
        config.models.roles.insert(
            "asr_stream".into(),
            ModelRoleConfig {
                deployment: "moonshine".into(),
                endpoint: Some("http://127.0.0.1:8088".into()),
                ..ModelRoleConfig::default()
            },
        );
        let err = validate(&config).unwrap_err().to_string();
        assert!(
            err.contains("asr_stream.endpoint must be a ws:// URL"),
            "{err}"
        );

        config.models.roles.get_mut("asr_stream").unwrap().endpoint =
            Some("ws://127.0.0.1:8088/v1/stream".into());
        config
            .models
            .roles
            .get_mut("asr_stream")
            .unwrap()
            .options
            .insert("turn_complete_threshold".into(), toml::Value::Float(0.75));
        config
            .models
            .roles
            .get_mut("asr_stream")
            .unwrap()
            .options
            .insert("action_delay_ms".into(), toml::Value::Integer(150));
        validate(&config).unwrap();

        config
            .models
            .roles
            .get_mut("asr_stream")
            .unwrap()
            .options
            .insert("hard_max_ms".into(), toml::Value::Integer(0));
        let err = validate(&config).unwrap_err().to_string();
        assert!(err.contains("hard_max_ms"), "{err}");
    }

    #[test]
    fn validation_catches_bad_values() {
        let mut config = Config::default();
        config.activation.wake_phrase = "  ".into();
        config.surfaces.push(SurfaceConfig {
            id: "a".into(),
            ..SurfaceConfig::default()
        });
        config.surfaces.push(SurfaceConfig {
            id: "a".into(),
            ..SurfaceConfig::default()
        });
        config.models.roles.insert(
            "asr".into(),
            ModelRoleConfig {
                deployment: String::new(),
                ..ModelRoleConfig::default()
            },
        );
        let err = validate(&config).unwrap_err().to_string();
        assert!(err.contains("wake_phrase"), "{err}");
        assert!(err.contains("duplicate surface id 'a'"), "{err}");
        assert!(err.contains("models.roles.asr.deployment"), "{err}");
    }
}
