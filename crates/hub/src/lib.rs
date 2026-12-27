//! media-hub daemon foundations: configuration, paths, service state, RPC
//! server, and diagnostics.

pub mod audio;
pub mod audio_rpc;
pub mod config;
pub mod doctor;
pub mod models;
pub mod models_rpc;
pub mod paths;
pub mod server;
pub mod service;
pub mod web;

pub use config::{load_config, Config, ConfigError, LoadedConfig};
pub use paths::RuntimePaths;
pub use service::Service;

/// Binary/daemon name.
pub const NAME: &str = "media-hub";
/// Crate version (0.1.0 for M0).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Initialize structured logging on stderr (`RUST_LOG`, then the config's
/// `hub.log_filter`, then `info`). Safe to call more than once.
pub fn init_tracing(default_filter: Option<&str>) {
    use tracing_subscriber::EnvFilter;
    let filter = std::env::var("RUST_LOG")
        .ok()
        .or_else(|| default_filter.map(str::to_owned))
        .unwrap_or_else(|| "info".to_owned());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new(filter))
        .with_writer(std::io::stderr)
        .try_init();
}
