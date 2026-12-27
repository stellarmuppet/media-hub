//! Role registry wiring shared by the daemon RPC and CLI doctor/status.

use crate::config::Config;
use media_hub_models::stream::{StreamClientConfig, StreamPolicyConfig};
use media_hub_models::{RoleBinding, RoleRegistry};
use media_hub_protocol::ModelRoleHealth;
use media_hub_web::StreamingAsrConfig;
use serde_json::{json, Value};
use std::path::PathBuf;

/// Build a [`RoleRegistry`] from the `[models]` config section.
pub fn registry_from_config(config: &Config) -> RoleRegistry {
    let roles = config.models.roles.iter().map(|(role, binding)| {
        let options = binding
            .options
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    serde_json::to_value(value).unwrap_or(Value::Null),
                )
            })
            .collect();
        RoleBinding {
            role: role.clone(),
            deployment: binding.deployment.clone(),
            preset: binding.preset.clone(),
            endpoint: binding.endpoint.clone(),
            options,
        }
    });
    RoleRegistry::from_parts(config.models.endpoint.clone(), roles)
}

fn binary_in_path(binary: &str) -> bool {
    if binary.contains('/') {
        return std::path::Path::new(binary).is_file();
    }
    std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path).any(|dir| {
                let candidate: PathBuf = dir.join(binary);
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

/// Build the optional streaming recognition role (`asr_stream`) from config.
/// Streaming endpoints must be explicit `ws://` URLs; policy options and the
/// client model/output configuration are validated here.
pub fn stream_asr_config(config: &Config) -> Result<Option<StreamingAsrConfig>, String> {
    if !config.models.roles.contains_key("asr_stream") {
        return Ok(None);
    }
    let registry = registry_from_config(config);
    let binding = registry
        .binding("asr_stream")
        .ok_or_else(|| "models.roles.asr_stream is not configured".to_owned())?;
    let endpoint = binding
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "models.roles.asr_stream.endpoint must set an explicit ws:// URL (e.g. ws://127.0.0.1:8088/v1/stream)"
                .to_owned()
        })?;
    if !endpoint.starts_with("ws://") {
        return Err(format!(
            "models.roles.asr_stream.endpoint must be a ws:// URL (got '{endpoint}')"
        ));
    }
    let client = StreamClientConfig::from_registry(&registry, "asr_stream")
        .map_err(|err| format!("models.roles.asr_stream: {err}"))?;
    let policy = StreamPolicyConfig::from_options(&binding.options)
        .map_err(|err| format!("models.roles.asr_stream.options: {err}"))?;
    Ok(Some(StreamingAsrConfig { client, policy }))
}

/// Health probe for one configured role. The `chat` role may use the
/// OpenCode subprocess adapter instead of an HTTP endpoint; `asr_stream`
/// probes the streaming WebSocket endpoint over TCP.
pub fn role_health(registry: &RoleRegistry, role: &str) -> ModelRoleHealth {
    let Some(binding) = registry.binding(role) else {
        return ModelRoleHealth {
            role: role.to_owned(),
            deployment: String::new(),
            endpoint: None,
            reachable: false,
            registration_ready: false,
            models: json!([]),
            error: Some("role is not configured".to_owned()),
        };
    };
    if role == "asr_stream" {
        let endpoint = binding.endpoint.clone();
        let client = match StreamClientConfig::from_registry(registry, role) {
            Ok(client) => client,
            Err(err) => {
                return ModelRoleHealth {
                    role: role.to_owned(),
                    deployment: binding.deployment.clone(),
                    endpoint,
                    reachable: false,
                    registration_ready: false,
                    models: json!([]),
                    error: Some(err.to_string()),
                };
            }
        };
        let probe = client.probe_tcp(std::time::Duration::from_millis(300));
        let reachable = probe.is_ok();
        return ModelRoleHealth {
            role: role.to_owned(),
            deployment: binding.deployment.clone(),
            endpoint: Some(client.endpoint.clone()),
            reachable,
            registration_ready: reachable,
            models: json!([{
                "id": client.model,
                "adapter": "stream",
                "protocol": media_hub_models::STREAM_PROTOCOL,
                "endpoint": client.ws_url().unwrap_or_else(|_| client.endpoint.clone()),
                "input_sample_rate": client.input_sample_rate,
            }]),
            error: probe.err(),
        };
    }
    if binding.option_str("adapter") == Some("opencode") {
        let binary = binding
            .option_str("binary")
            .unwrap_or("opencode")
            .to_owned();
        let available = binary_in_path(&binary);
        let model = binding.option_str("model").unwrap_or("opencode default");
        let workspace = binding.option_str("workspace").unwrap_or("(unset)");
        return ModelRoleHealth {
            role: role.to_owned(),
            deployment: binding.deployment.clone(),
            endpoint: None,
            reachable: available,
            registration_ready: available,
            models: json!([{
                "id": binding.deployment,
                "adapter": "opencode",
                "binary": binary,
                "model": model,
                "workspace": workspace,
            }]),
            error: if available {
                None
            } else {
                Some(format!("opencode binary '{binary}' not found in PATH"))
            },
        };
    }
    let endpoint = registry.resolved_endpoint(role).map(str::to_owned);
    let Some(endpoint) = endpoint else {
        return ModelRoleHealth {
            role: role.to_owned(),
            deployment: binding.deployment.clone(),
            endpoint: None,
            reachable: false,
            registration_ready: false,
            models: json!([]),
            error: Some("no endpoint configured for role".to_owned()),
        };
    };
    let client = match media_hub_models::LoomClient::new(&endpoint) {
        Ok(client) => client,
        Err(err) => {
            return ModelRoleHealth {
                role: role.to_owned(),
                deployment: binding.deployment.clone(),
                endpoint: Some(endpoint),
                reachable: false,
                registration_ready: false,
                models: json!([]),
                error: Some(err.to_string()),
            }
        }
    };
    let health = client.health();
    let models = health
        .models
        .iter()
        .map(|model| {
            json!({
                "id": model.id,
                "kind": model.kind,
                "registration": model.registration,
                "parameter_phase": model.parameter_phase,
                "endpoint": model.endpoint,
            })
        })
        .collect::<Vec<_>>();
    ModelRoleHealth {
        role: role.to_owned(),
        deployment: binding.deployment.clone(),
        endpoint: Some(endpoint),
        reachable: health.reachable,
        registration_ready: health.registration_ready,
        models: Value::Array(models),
        error: health.error,
    }
}

/// Health probes for all configured roles, ordered by role name.
pub fn health_all(registry: &RoleRegistry) -> Vec<ModelRoleHealth> {
    registry
        .roles
        .keys()
        .map(|role| role_health(registry, role))
        .collect()
}
