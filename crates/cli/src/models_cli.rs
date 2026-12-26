//! `models`, `asr`, and `tts` debug CLIs (M2) that talk directly to Loom or
//! the OpenCode adapter using the configured model role map.

use media_hub_hub::models::{health_all, registry_from_config};
use media_hub_hub::{Config, RuntimePaths};
use media_hub_models::{LoomClient, RoleBinding, RoleRegistry, SpeechRequest};
use media_hub_protocol::{methods, AppendResult};
use media_hub_rpc::client::RpcClient;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

fn registry_context(
    config: &Config,
    role: &str,
) -> Result<(RoleRegistry, RoleBinding, LoomClient), String> {
    let registry = registry_from_config(config);
    let binding = registry
        .binding(role)
        .ok_or_else(|| format!("no model role '{role}' configured under [models.roles]"))?
        .clone();
    let client = registry
        .client_for(role)
        .map_err(|err| format!("role '{role}': {err}"))?;
    Ok((registry, binding, client))
}

pub fn print_models_status(config: &Config, json: bool) -> Result<(), String> {
    let registry = registry_from_config(config);
    let health = health_all(&registry);
    if json {
        let value = json!({
            "default_endpoint": registry.default_endpoint,
            "roles": health,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if health.is_empty() {
        println!("no model roles configured (bind them under [models.roles.<role>])");
        return Ok(());
    }
    println!("roles:");
    for role in &health {
        let state = if role.reachable && role.registration_ready {
            "ready"
        } else if role.reachable {
            "not-ready"
        } else {
            "unreachable"
        };
        println!(
            "  {:<10} {:<42} {:<28} [{}]{}",
            role.role,
            role.deployment,
            role.endpoint.as_deref().unwrap_or("(adapter)"),
            state,
            role.error
                .as_deref()
                .map(|e| format!(" — {e}"))
                .unwrap_or_default()
        );
        if let Some(models) = role.models.as_array() {
            for model in models {
                if let Some(adapter) = model.get("adapter").and_then(Value::as_str) {
                    println!(
                        "             adapter={} model={} workspace={}",
                        adapter,
                        model.get("model").and_then(Value::as_str).unwrap_or("-"),
                        model
                            .get("workspace")
                            .and_then(Value::as_str)
                            .unwrap_or("-")
                    );
                } else {
                    println!(
                        "             server model={} kind={} registration={} parameter={}",
                        model.get("id").and_then(Value::as_str).unwrap_or("?"),
                        model.get("kind").and_then(Value::as_str).unwrap_or("-"),
                        model
                            .get("registration")
                            .and_then(Value::as_str)
                            .unwrap_or("-"),
                        model
                            .get("parameter_phase")
                            .and_then(Value::as_str)
                            .unwrap_or("-")
                    );
                }
            }
        }
    }
    Ok(())
}

pub fn run_models_catalog(config: &Config, role: Option<&str>, json: bool) -> Result<(), String> {
    let role = role.unwrap_or("chat");
    let (_, _, client) = registry_context(config, role)?;
    let catalog = client.models_value().map_err(|e| e.to_string())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "endpoint": client.endpoint(),
                "catalog": catalog,
            }))
            .map_err(|e| e.to_string())?
        );
    } else {
        println!("endpoint: {}", client.endpoint());
        let entries = catalog
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for entry in entries {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or("?");
            let loom = entry.get("loom");
            let kind = loom
                .and_then(|l| l.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("-");
            let registration = loom
                .and_then(|l| l.get("registration"))
                .and_then(Value::as_str)
                .unwrap_or("-");
            println!("  {id}  kind={kind} registration={registration}");
        }
    }
    Ok(())
}

pub fn run_models_voices_list(
    config: &Config,
    role: Option<&str>,
    json: bool,
) -> Result<(), String> {
    let role = role.unwrap_or("tts");
    let (_, _, client) = registry_context(config, role)?;
    let voices = client.list_voices().map_err(|e| e.to_string())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "endpoint": client.endpoint(),
                "voices": voices,
            }))
            .map_err(|e| e.to_string())?
        );
    } else {
        println!("endpoint: {}", client.endpoint());
        println!(
            "{}",
            serde_json::to_string_pretty(&voices).map_err(|e| e.to_string())?
        );
    }
    Ok(())
}

pub fn run_models_voices_register(
    config: &Config,
    role: Option<&str>,
    id: &str,
    file: &str,
    model: Option<&str>,
    json: bool,
) -> Result<(), String> {
    let role = role.unwrap_or("tts");
    let (_, binding, client) = registry_context(config, role)?;
    let wav = std::fs::read(file).map_err(|e| format!("cannot read {file}: {e}"))?;
    let filename = Path::new(file)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("voice.wav");
    let model = model.unwrap_or(&binding.deployment);
    let result = client
        .register_voice(id, model, &wav, filename)
        .map_err(|e| e.to_string())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "registered voice '{id}' at {}: {}",
            client.endpoint(),
            serde_json::to_string(&result).unwrap_or_default()
        );
    }
    Ok(())
}

pub fn run_asr_listen(
    config: &Config,
    file: &Path,
    role: &str,
    language: Option<&str>,
    prompt: Option<&str>,
    json: bool,
) -> Result<(), String> {
    let (_, binding, client) = registry_context(config, role)?;
    let effective_language = language
        .map(str::to_owned)
        .or_else(|| binding.option_str("language").map(str::to_owned));
    let effective_prompt = prompt
        .map(str::to_owned)
        .or_else(|| binding.option_str("prompt").map(str::to_owned));
    let transcription = client
        .transcribe_file(
            file,
            &binding.deployment,
            effective_language.as_deref(),
            effective_prompt.as_deref(),
        )
        .map_err(|e| e.to_string())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "role": role,
                "deployment": binding.deployment,
                "endpoint": client.endpoint(),
                "file": file.display().to_string(),
                "text": transcription.text,
                "elapsed_ms": transcription.elapsed_ms,
                "raw": transcription.raw,
            }))
            .map_err(|e| e.to_string())?
        );
    } else {
        println!("transcript: {}", transcription.text);
        println!(
            "elapsed_ms: {:.1}  role={} deployment={} endpoint={}",
            transcription.elapsed_ms,
            role,
            binding.deployment,
            client.endpoint()
        );
    }
    Ok(())
}

/// Write raw little-endian PCM16 mono bytes as a canonical RIFF/WAVE file.
pub fn write_pcm16_wav(path: &Path, sample_rate: u32, pcm: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let data_len = pcm.len() as u32;
    let riff_len = 36u32.saturating_add(data_len);
    let mut file = File::create(path)?;
    file.write_all(b"RIFF")?;
    file.write_all(&riff_len.to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&sample_rate.to_le_bytes())?;
    file.write_all(&(sample_rate * 2).to_le_bytes())?;
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_len.to_le_bytes())?;
    file.write_all(pcm)?;
    file.flush()?;
    let _ = file.seek(SeekFrom::Start(0));
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_tts_say(
    config: &Config,
    paths: &RuntimePaths,
    text: &str,
    role: &str,
    out: Option<&Path>,
    voice: Option<&str>,
    instructions: Option<&str>,
    seed: Option<u64>,
    play: bool,
    json: bool,
) -> Result<(), String> {
    let (_, binding, client) = registry_context(config, role)?;
    let voice = voice
        .map(str::to_owned)
        .or_else(|| binding.option_str("voice").map(str::to_owned));
    let instructions = instructions
        .map(str::to_owned)
        .or_else(|| binding.option_str("instructions").map(str::to_owned));
    let seed = seed.or_else(|| binding.option_u64("seed"));
    let request = SpeechRequest {
        model: binding.deployment.clone(),
        input: text.to_owned(),
        voice: voice.clone(),
        instructions: instructions.clone(),
        seed,
        speed: None,
    };
    let (pcm, result) = client.speak_all(&request).map_err(|e| e.to_string())?;
    let out_path = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| paths.state_dir.join("tts-say.wav"));
    write_pcm16_wav(&out_path, 24_000, &pcm)
        .map_err(|e| format!("write {}: {e}", out_path.display()))?;
    let audio_s = pcm.len() as f64 / 48_000.0;
    let rtf = if audio_s > 0.0 {
        (result.total_ms / 1000.0) / audio_s
    } else {
        0.0
    };
    if play {
        let mut rpc = RpcClient::connect(&paths.socket_path).await.map_err(|e| {
            format!(
                "cannot reach media-hub daemon at {}: {e} (start `media-hub serve`)",
                paths.socket_path.display()
            )
        })?;
        let value = rpc
            .call(
                methods::AUDIO_APPEND,
                Some(json!({
                    "file": out_path.display().to_string(),
                    "stream": "tts.response",
                    "class": "response",
                })),
            )
            .await
            .map_err(|e| e.to_string())?;
        let appended: AppendResult =
            serde_json::from_value(value).map_err(|e| format!("unexpected append result: {e}"))?;
        tokio::time::sleep(Duration::from_millis(appended.duration_ms + 120)).await;
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "role": role,
                "deployment": binding.deployment,
                "endpoint": client.endpoint(),
                "voice": voice,
                "instructions": instructions,
                "seed": seed,
                "out": out_path.display().to_string(),
                "pcm_bytes": pcm.len(),
                "audio_seconds": audio_s,
                "ttfa_ms": result.first_chunk_ms,
                "total_ms": result.total_ms,
                "chunks": result.chunks,
                "rtf": rtf,
                "played": play,
            }))
            .map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "saved {} ({:.2} s audio, {} bytes) ttfa_ms={:.1} total_ms={:.1} rtf={:.3} chunks={}",
            out_path.display(),
            audio_s,
            pcm.len(),
            result.first_chunk_ms,
            result.total_ms,
            rtf,
            result.chunks
        );
        println!(
            "role={} deployment={} endpoint={} voice={} seed={}",
            role,
            binding.deployment,
            client.endpoint(),
            voice.as_deref().unwrap_or("(default)"),
            seed.map(|s| s.to_string())
                .unwrap_or_else(|| "(default)".to_owned())
        );
    }
    Ok(())
}
