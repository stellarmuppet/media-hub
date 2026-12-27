//! Web surface for media-hub: embedded static SPA/PWA assets + the
//! `/ws` WebSocket subset of `mh.surface.v1`.
//!
//! The hub daemon owns the listener and session state. This crate is kept
//! independent of `media-hub-hub` (no cycle): the daemon supplies a
//! `PipelineFactory` (per-connection shared `VoicePipeline`) and an optional
//! `EventSink` (hub event log/trace integration) when constructing
//! [`WebRuntime`].

pub mod assets;
mod http;
mod session;

use serde::{Deserialize, Serialize};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;

pub const DEFAULT_LISTEN: &str = "127.0.0.1:8787";
pub const DEFAULT_SURFACE_ID: &str = "web";
pub const DEFAULT_MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;

/// `[web]` configuration section. Loopback only; TLS is terminated by
/// Tailscale Serve (or another local reverse proxy) in v0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebConfig {
    pub enabled: bool,
    pub listen: String,
    pub surface_id: String,
    /// Maximum buffered PCM16 input bytes per PTT turn.
    pub max_input_bytes: usize,
    /// Reserved upload limit for the attachment pipeline (`sw-0jb.5`).
    pub max_attachment_bytes: u64,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            listen: DEFAULT_LISTEN.to_owned(),
            surface_id: DEFAULT_SURFACE_ID.to_owned(),
            max_input_bytes: DEFAULT_MAX_INPUT_BYTES,
            max_attachment_bytes: DEFAULT_MAX_ATTACHMENT_BYTES,
        }
    }
}

impl WebConfig {
    /// Semantic validation messages (used by hub config validation).
    pub fn validation_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        let listen = self.listen.trim();
        if listen.is_empty() {
            errors.push("web.listen must not be empty".to_owned());
        } else {
            match listen.parse::<SocketAddr>() {
                Ok(addr) => {
                    if !addr.ip().is_loopback() {
                        errors.push(format!(
                            "web.listen must bind a loopback address (got '{listen}'); TLS is terminated by Tailscale Serve"
                        ));
                    }
                }
                Err(err) => errors.push(format!(
                    "web.listen must be an IP:port socket address (got '{listen}'): {err}"
                )),
            }
        }
        if self.surface_id.trim().is_empty() {
            errors.push("web.surface_id must not be empty".to_owned());
        }
        if self.max_input_bytes < 4_800 || self.max_input_bytes > 64 * 1024 * 1024 {
            errors.push("web.max_input_bytes must be within 4800..=67108864".to_owned());
        }
        if self.max_attachment_bytes == 0 || self.max_attachment_bytes > 512 * 1024 * 1024 {
            errors.push("web.max_attachment_bytes must be within 1..=536870912".to_owned());
        }
        errors
    }

    pub fn socket_addr(&self) -> Result<SocketAddr, String> {
        self.listen
            .trim()
            .parse::<SocketAddr>()
            .map_err(|err| format!("invalid web.listen '{}': {err}", self.listen))
    }
}

/// Hub event-log integration boundary (implemented by the daemon's Service).
pub trait EventSink: Send + Sync {
    fn record(&self, kind: &str, session_id: Option<&str>, payload: serde_json::Value);
}

/// Creates one shared voice pipeline per web connection (conversation state
/// and OpenCode session live on the pipeline).
pub trait PipelineFactory: Send + Sync {
    fn create(&self) -> Result<Arc<media_hub_voice::VoicePipeline>, String>;
}

/// Runtime supplied by the daemon when starting the web listener.
pub struct WebRuntime {
    pub config: WebConfig,
    pub pipeline_factory: Arc<dyn PipelineFactory>,
    pub events: Option<Arc<dyn EventSink>>,
    pub companion_name: String,
}

impl WebRuntime {
    pub fn new(
        config: WebConfig,
        pipeline_factory: Arc<dyn PipelineFactory>,
        events: Option<Arc<dyn EventSink>>,
    ) -> Self {
        Self {
            config,
            pipeline_factory,
            events,
            companion_name: "Companion".to_owned(),
        }
    }

    pub fn with_companion_name(mut self, name: impl Into<String>) -> Self {
        self.companion_name = name.into();
        self
    }
}

/// Bind the loopback HTTP/WS listener.
pub async fn bind(listen: &str) -> io::Result<TcpListener> {
    TcpListener::bind(listen.trim()).await
}

/// Serve static assets, `/healthz`, `/api/attachments` (reserved stub), and
/// `/ws` until shutdown is requested.
pub async fn serve(
    listener: TcpListener,
    runtime: Arc<WebRuntime>,
    mut shutdown: watch::Receiver<bool>,
) -> io::Result<()> {
    let mut connections: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _peer)) => {
                        let _ = stream.set_nodelay(true);
                        let runtime = Arc::clone(&runtime);
                        let shutdown = shutdown.clone();
                        connections.spawn(async move {
                            if let Err(err) = http::handle_connection(stream, runtime, shutdown).await {
                                tracing::debug!(%err, "web connection ended");
                            }
                        });
                    }
                    Err(err) => {
                        tracing::warn!(%err, "web accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
    connections.abort_all();
    while connections.join_next().await.is_some() {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_config_defaults_and_validation() {
        let config = WebConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.listen, "127.0.0.1:8787");
        assert_eq!(config.surface_id, "web");
        assert!(config.validation_errors().is_empty());

        let mut bad = config.clone();
        bad.listen = "0.0.0.0:8787".to_owned();
        assert!(bad
            .validation_errors()
            .iter()
            .any(|e| e.contains("loopback")));
        bad.listen = "localhost:8787".to_owned();
        assert!(bad
            .validation_errors()
            .iter()
            .any(|e| e.contains("IP:port")));
        bad.listen = "127.0.0.1:8787".to_owned();
        bad.surface_id = "  ".to_owned();
        bad.max_input_bytes = 10;
        bad.max_attachment_bytes = 0;
        let errors = bad.validation_errors().join("; ");
        assert!(errors.contains("surface_id"), "{errors}");
        assert!(errors.contains("max_input_bytes"), "{errors}");
        assert!(errors.contains("max_attachment_bytes"), "{errors}");
    }
}
