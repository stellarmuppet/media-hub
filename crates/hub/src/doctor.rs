//! Health checks for `system.doctor` / `media-hub doctor`.
//!
//! M0 checks are deliberately simple: config load, socket reachability, state
//! dir, Loom endpoint reachability (TCP/Unix connect only — no HTTP yet), and
//! role configuration. Audio/PipeWire, model protocol conformance and turn
//! loop checks arrive with M1–M4.

use crate::config::{Config, ConfigError};
use crate::paths::RuntimePaths;
use crate::server::started_log_path;
use crate::{NAME, VERSION};
use media_hub_protocol::{CheckStatus, DoctorCheck, DoctorReport, EVENT_SCHEMA_VERSION};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::Path;
use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_millis(300);

fn check(name: &str, status: CheckStatus, detail: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        name: name.to_owned(),
        status,
        detail: detail.into(),
        hint: None,
    }
}

fn check_with_hint(
    name: &str,
    status: CheckStatus,
    detail: impl Into<String>,
    hint: impl Into<String>,
) -> DoctorCheck {
    DoctorCheck {
        name: name.to_owned(),
        status,
        detail: detail.into(),
        hint: Some(hint.into()),
    }
}

/// Probe the configured Loom endpoint (connect only).
pub fn probe_loom(endpoint: Option<&str>) -> DoctorCheck {
    let Some(endpoint) = endpoint else {
        return check_with_hint(
            "loom",
            CheckStatus::Warn,
            "no Loom endpoint configured (model roles arrive in M2)",
            "set [models] endpoint = \"unix:/path/to/loom.sock\" or \"http://127.0.0.1:PORT\" in config.toml",
        );
    };
    let endpoint = endpoint.trim();
    if let Some(socket) = endpoint.strip_prefix("unix:") {
        return probe_unix(socket);
    }
    if endpoint.starts_with('/') {
        return probe_unix(endpoint);
    }
    if let Some(rest) = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))
    {
        let authority = rest.split('/').next().unwrap_or(rest);
        let address = if authority.contains(':') {
            authority.to_owned()
        } else {
            format!("{authority}:80")
        };
        match address.to_socket_addrs() {
            Ok(addrs) => {
                for addr in addrs {
                    if TcpStream::connect_timeout(&addr, PROBE_TIMEOUT).is_ok() {
                        return check("loom", CheckStatus::Ok, format!("reachable at {endpoint}"));
                    }
                }
                check_with_hint(
                    "loom",
                    CheckStatus::Error,
                    format!("cannot connect to {endpoint}"),
                    "start loom-serve or fix [models] endpoint in config.toml",
                )
            }
            Err(err) => check_with_hint(
                "loom",
                CheckStatus::Error,
                format!("cannot resolve {endpoint}: {err}"),
                "fix [models] endpoint in config.toml",
            ),
        }
    } else {
        check_with_hint(
            "loom",
            CheckStatus::Warn,
            format!("unsupported Loom endpoint scheme: {endpoint}"),
            "use unix:/path/to/socket or http://host:port",
        )
    }
}

fn probe_unix(socket: &str) -> DoctorCheck {
    match StdUnixStream::connect(Path::new(socket)) {
        Ok(_) => check(
            "loom",
            CheckStatus::Ok,
            format!("reachable at unix:{socket}"),
        ),
        Err(err) => check_with_hint(
            "loom",
            CheckStatus::Error,
            format!("cannot connect to unix:{socket}: {err}"),
            "start loom-serve on that socket or fix [models] endpoint in config.toml",
        ),
    }
}

fn roles_check(config: &Config) -> DoctorCheck {
    if config.models.roles.is_empty() {
        return check_with_hint(
            "roles",
            CheckStatus::Warn,
            "no model roles configured yet",
            "bind roles under [models.roles.<role>] (e.g. chat, asr, tts, transcribe)",
        );
    }
    let registry = crate::models::registry_from_config(config);
    let health = crate::models::health_all(&registry);
    let mut parts = Vec::new();
    let mut any_problem = false;
    for role in &health {
        let is_opencode = registry
            .binding(&role.role)
            .and_then(|binding| binding.option_str("adapter"))
            == Some("opencode");
        let endpoint = role.endpoint.as_deref().unwrap_or(if is_opencode {
            "adapter:opencode"
        } else {
            "(no endpoint)"
        });
        let state = if role.reachable && role.registration_ready {
            "ready"
        } else {
            any_problem = true;
            if role.reachable {
                "not-ready"
            } else {
                "unreachable"
            }
        };
        parts.push(format!(
            "{}={}@{endpoint}[{state}]",
            role.role, role.deployment
        ));
    }
    let detail = parts.join(", ");
    if any_problem {
        check_with_hint(
            "roles",
            CheckStatus::Warn,
            detail,
            "start the configured Loom servers (or fix [models] endpoints); `media-hub models status` shows details",
        )
    } else {
        check("roles", CheckStatus::Ok, detail)
    }
}

fn audio_service_check(audio: &crate::audio::AudioStartupInfo) -> DoctorCheck {
    if audio.backend == "pipewire" {
        check(
            "audio",
            CheckStatus::Ok,
            format!("PipeWire backend active: {}", audio.detail),
        )
    } else if audio.requested_backend == "simulated" {
        check(
            "audio",
            CheckStatus::Ok,
            format!("simulated backend: {}", audio.detail),
        )
    } else if audio.requested_backend == "pipewire" {
        check_with_hint(
            "audio",
            CheckStatus::Error,
            format!(
                "PipeWire requested but unavailable: {}",
                audio.fallback_error.as_deref().unwrap_or("unknown error")
            ),
            "check PipeWire (`pactl info`, `pw-cli info 0`) or set [audio] backend = \"auto\" / \"simulated\"",
        )
    } else {
        check_with_hint(
            "audio",
            CheckStatus::Warn,
            format!("simulated fallback: {}", audio.detail),
            "start PipeWire or set [audio] backend = \"simulated\" to acknowledge the simulated backend",
        )
    }
}

fn audio_offline_check(config: &Config) -> DoctorCheck {
    if config.audio.backend == "simulated" {
        return check(
            "audio",
            CheckStatus::Ok,
            "simulated backend configured (no devices needed)",
        );
    }
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
    let socket = runtime_dir
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/run/user/1000"))
        .join("pipewire-0");
    if socket.exists() {
        check(
            "audio",
            CheckStatus::Ok,
            format!(
                "PipeWire runtime socket present at {} (daemon not running; start `media-hub serve`)",
                socket.display()
            ),
        )
    } else {
        check_with_hint(
            "audio",
            CheckStatus::Warn,
            format!(
                "PipeWire runtime socket not found at {} (serve would use the simulated fallback)",
                socket.display()
            ),
            "start PipeWire or set [audio] backend = \"simulated\"",
        )
    }
}

/// Checks performed inside the running daemon (socket is known-good).
pub fn service_report(
    paths: &RuntimePaths,
    config: &Config,
    config_exists: bool,
    event_total: u64,
    log_path: &Path,
    subscriptions: u64,
    audio: &crate::audio::AudioStartupInfo,
) -> DoctorReport {
    let mut checks = vec![
        check(
            "version",
            CheckStatus::Ok,
            format!("{NAME} {VERSION} (mh.rpc.v1, event schema {EVENT_SCHEMA_VERSION})"),
        ),
        if config_exists {
            check(
                "config",
                CheckStatus::Ok,
                format!("{}", paths.config_path.display()),
            )
        } else {
            check_with_hint(
                "config",
                CheckStatus::Warn,
                format!(
                    "config file not found at {} (using defaults)",
                    paths.config_path.display()
                ),
                "create config.toml or pass --config",
            )
        },
        check(
            "socket",
            CheckStatus::Ok,
            format!("listening at {}", paths.socket_path.display()),
        ),
        check(
            "state_dir",
            CheckStatus::Ok,
            format!(
                "{} ({} events logged to {})",
                paths.state_dir.display(),
                event_total,
                log_path.display()
            ),
        ),
        probe_loom(config.models.endpoint.as_deref()),
        roles_check(config),
        audio_service_check(audio),
        check(
            "events",
            CheckStatus::Ok,
            format!("{subscriptions} live subscriber(s)"),
        ),
    ];
    checks.shrink_to_fit();
    DoctorReport::new(checks)
}

/// Checks performed by the CLI when the daemon is not reachable.
pub fn offline_report(
    paths: &RuntimePaths,
    config: &Config,
    config_error: Option<&ConfigError>,
) -> DoctorReport {
    let config_check = match config_error {
        Some(err) => check_with_hint(
            "config",
            CheckStatus::Error,
            format!("{err}"),
            "fix config.toml (see `media-hub schema` / design docs); defaults were used for other checks",
        ),
        None if paths.config_exists => check(
            "config",
            CheckStatus::Ok,
            format!("{}", paths.config_path.display()),
        ),
        None => check_with_hint(
            "config",
            CheckStatus::Warn,
            format!(
                "config file not found at {} (using defaults)",
                paths.config_path.display()
            ),
            "create config.toml or pass --config",
        ),
    };
    let socket_check = match StdUnixStream::connect(&paths.socket_path) {
        Ok(_) => check(
            "socket",
            CheckStatus::Ok,
            format!("daemon reachable at {}", paths.socket_path.display()),
        ),
        Err(err) => check_with_hint(
            "socket",
            CheckStatus::Error,
            format!(
                "no daemon listening at {}: {err}",
                paths.socket_path.display()
            ),
            "start the daemon with `media-hub serve`",
        ),
    };
    let state_check = if paths.state_dir.exists() {
        check(
            "state_dir",
            CheckStatus::Ok,
            format!(
                "{} (log path: {})",
                paths.state_dir.display(),
                started_log_path(paths).display()
            ),
        )
    } else {
        check_with_hint(
            "state_dir",
            CheckStatus::Warn,
            format!("{} does not exist yet", paths.state_dir.display()),
            "created automatically by `media-hub serve`",
        )
    };
    let checks = vec![
        check(
            "version",
            CheckStatus::Ok,
            format!("{NAME} {VERSION} (mh.rpc.v1, event schema {EVENT_SCHEMA_VERSION})"),
        ),
        config_check,
        socket_check,
        state_check,
        probe_loom(config.models.endpoint.as_deref()),
        roles_check(config),
        audio_offline_check(config),
    ];
    DoctorReport::new(checks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_loom_endpoint_is_a_warning() {
        let result = probe_loom(None);
        assert_eq!(result.name, "loom");
        assert_eq!(result.status, CheckStatus::Warn);
        assert!(result.hint.is_some());
    }

    #[test]
    fn unreachable_unix_loom_endpoint_is_an_error() {
        let result = probe_loom(Some("unix:/tmp/media-hub-no-such-loom.sock"));
        assert_eq!(result.status, CheckStatus::Error);
        assert!(
            result.detail.contains("cannot connect"),
            "{}",
            result.detail
        );
    }

    #[test]
    fn unsupported_scheme_warns() {
        let result = probe_loom(Some("ftp://example"));
        assert_eq!(result.status, CheckStatus::Warn);
    }

    #[test]
    fn roles_check_reports_bindings() {
        let mut config = Config::default();
        config.models.endpoint = Some("http://127.0.0.1:9".into());
        config.models.roles.insert(
            "asr".into(),
            crate::config::ModelRoleConfig {
                deployment: "qwen3-asr-1.7b".into(),
                ..Default::default()
            },
        );
        let result = roles_check(&config);
        assert_eq!(result.status, CheckStatus::Warn);
        assert!(
            result
                .detail
                .contains("asr=qwen3-asr-1.7b@http://127.0.0.1:9"),
            "{}",
            result.detail
        );
    }

    #[test]
    fn offline_report_is_ok_false_without_daemon() {
        let config = Config::default();
        let tmp = tempfile::tempdir().unwrap();
        let mut config_owned = config.clone();
        config_owned.hub.socket_path = Some(tmp.path().join("missing.sock"));
        config_owned.hub.state_dir = Some(tmp.path().join("state"));
        let paths = RuntimePaths::resolve(Some(&tmp.path().join("config.toml")), &config_owned);
        let report = offline_report(&paths, &config_owned, None);
        assert!(!report.ok);
        assert!(report
            .checks
            .iter()
            .any(|c| c.name == "socket" && c.status == CheckStatus::Error));
    }
}
