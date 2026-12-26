//! Model role registry: config role -> deployment/endpoint binding.

use crate::loom::{LoomClient, LoomError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoleBinding {
    pub role: String,
    pub deployment: String,
    #[serde(default)]
    pub preset: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
}

impl RoleBinding {
    pub fn option_str(&self, key: &str) -> Option<&str> {
        self.options.get(key).and_then(Value::as_str)
    }

    pub fn option_u64(&self, key: &str) -> Option<u64> {
        self.options.get(key).and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_i64().and_then(|n| u64::try_from(n).ok()))
                .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
        })
    }

    pub fn option_f64(&self, key: &str) -> Option<f64> {
        self.options.get(key).and_then(|value| {
            value
                .as_f64()
                .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
        })
    }

    pub fn option_bool(&self, key: &str) -> Option<bool> {
        self.options.get(key).and_then(Value::as_bool)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoleRegistry {
    pub default_endpoint: Option<String>,
    pub roles: BTreeMap<String, RoleBinding>,
}

impl RoleRegistry {
    pub fn from_parts(
        default_endpoint: Option<String>,
        roles: impl IntoIterator<Item = RoleBinding>,
    ) -> Self {
        let mut map = BTreeMap::new();
        for binding in roles {
            map.insert(binding.role.clone(), binding);
        }
        Self {
            default_endpoint,
            roles: map,
        }
    }

    pub fn binding(&self, role: &str) -> Option<&RoleBinding> {
        self.roles.get(role)
    }

    pub fn resolved_endpoint(&self, role: &str) -> Option<&str> {
        let binding = self.roles.get(role)?;
        binding
            .endpoint
            .as_deref()
            .or(self.default_endpoint.as_deref())
    }

    pub fn client_for(&self, role: &str) -> Result<LoomClient, RoleError> {
        let Some(binding) = self.roles.get(role) else {
            return Err(RoleError::MissingRole(role.to_owned()));
        };
        let endpoint = binding
            .endpoint
            .as_deref()
            .or(self.default_endpoint.as_deref())
            .ok_or_else(|| RoleError::MissingEndpoint(role.to_owned()))?;
        Ok(LoomClient::new(endpoint)?)
    }

    pub fn resolved_bindings(&self) -> Vec<ResolvedRole> {
        self.roles
            .values()
            .map(|binding| ResolvedRole {
                role: binding.role.clone(),
                deployment: binding.deployment.clone(),
                preset: binding.preset.clone(),
                endpoint: binding
                    .endpoint
                    .clone()
                    .or_else(|| self.default_endpoint.clone()),
                options: binding.options.clone(),
            })
            .collect()
    }

    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();
        for (role, binding) in &self.roles {
            if role.trim().is_empty() {
                errors.push("models.roles keys must not be empty".to_owned());
            }
            if binding.deployment.trim().is_empty() {
                errors.push(format!("models.roles.{role}.deployment must not be empty"));
            }
            if self.resolved_endpoint(role).is_none()
                && binding.option_str("adapter") != Some("opencode")
            {
                errors.push(format!(
                    "models.roles.{role} has no endpoint (set role endpoint or [models] endpoint)"
                ));
            }
        }
        errors
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedRole {
    pub role: String,
    pub deployment: String,
    pub preset: Option<String>,
    pub endpoint: Option<String>,
    pub options: BTreeMap<String, Value>,
}

#[derive(Debug, thiserror::Error)]
pub enum RoleError {
    #[error("no model role configured for '{0}'")]
    MissingRole(String),
    #[error("role '{0}' has no resolved endpoint")]
    MissingEndpoint(String),
    #[error(transparent)]
    Loom(#[from] LoomError),
}
