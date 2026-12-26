//! RPC dispatch for the `models.*` namespace (M2 model plane).

use crate::models::{health_all, registry_from_config};
use crate::service::Service;
use media_hub_models::http::HttpError;
use media_hub_models::{LoomClient, LoomError, RoleRegistry};
use media_hub_protocol::*;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::sync::Arc;

fn parse_params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, RpcError> {
    let value = match params {
        None | Some(Value::Null) => json!({}),
        Some(value) => value,
    };
    serde_json::from_value(value).map_err(|err| {
        RpcError::new(ErrorCode::InvalidParams, format!("invalid params: {err}"))
            .with_hint("run `media-hub schema` for models.* method summaries")
    })
}

fn to_value<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|err| {
        RpcError::new(
            ErrorCode::Internal,
            format!("failed to serialize models response: {err}"),
        )
    })
}

fn map_loom_err(err: LoomError) -> RpcError {
    match err {
        LoomError::Http(HttpError::InvalidEndpoint(message)) => RpcError::new(
            ErrorCode::InvalidParams,
            format!("invalid Loom endpoint: {message}"),
        )
        .with_hint("use http://127.0.0.1:PORT or unix:/path/to/loom.sock"),
        LoomError::Http(HttpError::Connect(message)) => RpcError::new(
            ErrorCode::BackendUnavailable,
            format!("cannot reach Loom: {message}"),
        )
        .with_hint("start loom-serve for the configured role or fix [models] config"),
        LoomError::Http(HttpError::Status { code, body }) => {
            let error_code = match code {
                400 | 409 | 422 => ErrorCode::InvalidParams,
                404 => ErrorCode::NotFound,
                500..=599 => ErrorCode::BackendUnavailable,
                _ => ErrorCode::Internal,
            };
            RpcError::new(error_code, format!("Loom HTTP {code}: {body}"))
        }
        LoomError::Http(other) => RpcError::new(ErrorCode::Internal, other.to_string()),
        LoomError::Json(err) => RpcError::new(
            ErrorCode::Internal,
            format!("invalid JSON from Loom: {err}"),
        ),
        LoomError::Unexpected(message) => RpcError::new(ErrorCode::Internal, message),
    }
}

fn client_for(registry: &RoleRegistry, role: &str) -> Result<LoomClient, RpcError> {
    registry.client_for(role).map_err(|err| match err {
        media_hub_models::RoleError::MissingRole(role) => RpcError::new(
            ErrorCode::NotFound,
            format!("no model role configured for '{role}'"),
        )
        .with_hint("bind it under [models.roles.<role>] in config.toml"),
        media_hub_models::RoleError::MissingEndpoint(role) => RpcError::new(
            ErrorCode::InvalidParams,
            format!("role '{role}' has no endpoint"),
        )
        .with_hint("set [models] endpoint or [models.roles.<role>] endpoint"),
        media_hub_models::RoleError::Loom(err) => map_loom_err(err),
    })
}

pub(crate) fn dispatch(
    service: &Arc<Service>,
    method: &str,
    params: Option<Value>,
) -> Option<Result<Value, RpcError>> {
    Some(dispatch_inner(service, method, params))
}

fn dispatch_inner(
    service: &Arc<Service>,
    method: &str,
    params: Option<Value>,
) -> Result<Value, RpcError> {
    let config = service.config();
    let registry = registry_from_config(&config);
    match method {
        methods::MODELS_ROLES => to_value(ModelRolesResult {
            default_endpoint: registry.default_endpoint.clone(),
            roles: registry
                .resolved_bindings()
                .into_iter()
                .map(|role| ModelRoleInfo {
                    role: role.role,
                    deployment: role.deployment,
                    preset: role.preset,
                    endpoint: role.endpoint,
                    options: serde_json::to_value(role.options).unwrap_or(Value::Null),
                })
                .collect(),
        }),
        methods::MODELS_CATALOG => {
            let parsed: ModelsCatalogParams = parse_params(params)?;
            let role = parsed.role.as_deref().unwrap_or("chat");
            let client = client_for(&registry, role)?;
            let catalog = client.models_value().map_err(map_loom_err)?;
            to_value(ModelsCatalogResult {
                endpoint: client.endpoint(),
                catalog,
            })
        }
        methods::MODELS_HEALTH => to_value(ModelsHealthResult {
            roles: health_all(&registry),
        }),
        methods::MODELS_VOICES_LIST => {
            let parsed: ModelsVoicesListParams = parse_params(params)?;
            let role = parsed.role.as_deref().unwrap_or("tts");
            let client = client_for(&registry, role)?;
            let voices = client.list_voices().map_err(map_loom_err)?;
            to_value(ModelsVoicesListResult {
                endpoint: client.endpoint(),
                voices,
            })
        }
        methods::MODELS_VOICES_REGISTER => {
            let parsed: ModelsVoicesRegisterParams = parse_params(params)?;
            let role = parsed.role.as_deref().unwrap_or("tts");
            let binding = registry
                .binding(role)
                .ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::NotFound,
                        format!("no model role configured for '{role}'"),
                    )
                    .with_hint("bind it under [models.roles.<role>] in config.toml")
                })?
                .clone();
            let client = client_for(&registry, role)?;
            let wav = std::fs::read(&parsed.file).map_err(|err| {
                RpcError::new(
                    ErrorCode::NotFound,
                    format!("cannot read voice file '{}': {err}", parsed.file),
                )
            })?;
            let filename = parsed.filename.clone().unwrap_or_else(|| {
                std::path::Path::new(&parsed.file)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("voice.wav")
                    .to_owned()
            });
            let model = parsed.model.unwrap_or(binding.deployment);
            let result = client
                .register_voice(&parsed.id, &model, &wav, &filename)
                .map_err(map_loom_err)?;
            let trace_id = service.mint_trace_id();
            service.record_event(
                "models.voices.register",
                Some(trace_id.clone()),
                None,
                json!({"role": role, "id": parsed.id, "file": parsed.file, "result": result}),
            );
            to_value(ModelsVoicesRegisterResult {
                trace_id,
                endpoint: client.endpoint(),
                result,
            })
        }
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method '{other}'"),
        )
        .with_hint("run `media-hub schema` to list models.* methods")),
    }
}
