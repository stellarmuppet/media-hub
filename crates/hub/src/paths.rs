//! XDG config/runtime/state path resolution.

use crate::config::Config;
use std::path::{Path, PathBuf};

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn home_dir() -> PathBuf {
    env_path("HOME").unwrap_or_else(|| PathBuf::from("."))
}

/// `$XDG_CONFIG_HOME` or `~/.config`.
pub fn config_home() -> PathBuf {
    env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home_dir().join(".config"))
}

/// `$XDG_STATE_HOME` or `~/.local/state`.
pub fn state_home() -> PathBuf {
    env_path("XDG_STATE_HOME").unwrap_or_else(|| home_dir().join(".local/state"))
}

/// Default config file path (`$XDG_CONFIG_HOME/media-hub/config.toml`).
pub fn default_config_path() -> PathBuf {
    config_home().join("media-hub").join("config.toml")
}

/// Resolved runtime paths for one daemon/CLI invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePaths {
    pub config_path: PathBuf,
    pub config_explicit: bool,
    pub config_exists: bool,
    pub socket_path: PathBuf,
    pub state_dir: PathBuf,
}

impl RuntimePaths {
    /// Resolve config path (from `--config` or XDG default), socket path, and
    /// state dir from the environment plus config overrides.
    pub fn resolve(config_flag: Option<&Path>, config: &Config) -> Self {
        let config_path = config_flag
            .map(Path::to_path_buf)
            .unwrap_or_else(default_config_path);
        let state_dir = config
            .hub
            .state_dir
            .clone()
            .unwrap_or_else(|| state_home().join("media-hub"));
        let socket_path = config.hub.socket_path.clone().unwrap_or_else(|| {
            let runtime = env_path("XDG_RUNTIME_DIR").unwrap_or_else(|| state_dir.join("run"));
            runtime.join("media-hub").join("hub.sock")
        });
        let config_exists = config_path.exists();
        Self {
            config_path,
            config_explicit: config_flag.is_some(),
            config_exists,
            socket_path,
            state_dir,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_overrides_paths() {
        let config = Config::default();
        let paths = RuntimePaths::resolve(Some(Path::new("/tmp/x/config.toml")), &config);
        assert_eq!(paths.config_path, PathBuf::from("/tmp/x/config.toml"));
        assert!(paths.config_explicit);
        assert!(paths.socket_path.ends_with("media-hub/hub.sock"));

        let mut config = Config::default();
        config.hub.socket_path = Some(PathBuf::from("/tmp/sock"));
        config.hub.state_dir = Some(PathBuf::from("/tmp/state"));
        let paths = RuntimePaths::resolve(None, &config);
        assert_eq!(paths.socket_path, PathBuf::from("/tmp/sock"));
        assert_eq!(paths.state_dir, PathBuf::from("/tmp/state"));
        assert!(paths.config_path.ends_with("media-hub/config.toml"));
    }
}
