//! Wire protocol types shared by the media-hub daemon and its clients.
//!
//! This crate is pure data: no I/O, no async runtime, no filesystem access.
//! It defines the `mh.rpc.v1` control-plane messages, the event envelope and
//! log header, decision question/outcome shapes, and the `mh.surface.v1`
//! binary audio frame header.

pub mod audio;
pub mod decision;
pub mod event;
pub mod ids;
pub mod results;
pub mod rpc;
pub mod schema;
pub mod surface;

pub use audio::*;
pub use decision::*;
pub use event::*;
pub use ids::*;
pub use results::*;
pub use rpc::*;
pub use schema::*;
pub use surface::*;

/// Version string of the control plane (JSON-RPC over the Unix socket).
pub const RPC_PROTOCOL: &str = "mh.rpc.v1";
/// Version string of the remote surface protocol.
pub const SURFACE_PROTOCOL: &str = "mh.surface.v1";
/// Schema version stamped on events (and on the event log header line).
pub const EVENT_SCHEMA_VERSION: u32 = 1;
/// `type` value of the first line of a JSONL event log file.
pub const EVENT_LOG_HEADER_TYPE: &str = "log_header";
