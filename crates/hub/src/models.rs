//! Role registry wiring shared by the daemon RPC and CLI doctor/status.

use crate::config::Config;
use media_hub_models::{RoleBinding, RoleRegistry};
use media_hub_protocol::ModelRoleHealth;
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

/// Health probe for one configured role. The `chat` role may use the
/// OpenCode subprocess adapter instead of an HTTP endpoint.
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
