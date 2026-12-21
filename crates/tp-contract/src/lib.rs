//! # tp-contract: shared protocol vocabulary
//!
//! This crate contains data and error types. It uses no I/O, processes, tokio or unsafe code.
//!
//! Reasons for a dedicated contract crate:
//!
//! The UI and daemon share one vocabulary across their process boundary. Changes to it affect both
//! consumers. Minimal dependencies (serde and serde_json) let either side depend on it without cycles; Cargo
//! enforces the dependency direction. The closed [`ErrorCode`](crate::error::ErrorCode) enum in `Result<_, ErrorBody>` excludes
//! Retry, Fallback and Degraded, preventing implicit recovery paths in the protocol.
//!
//! The process boundary is the AF_UNIX transport and these frame types. No trait is needed to wrap a single
//! implementation.
#![forbid(unsafe_code)]

pub mod error;
pub mod model;
pub mod protocol;

/// Wire protocol version. Changing it breaks compatibility: reject clients and daemons with different
/// versions explicitly.
pub const PROTOCOL_VERSION: u32 = 12;

/// Maximum frame size (1 MiB). Reject larger frames with `invalid_request`; the protocol does not
/// reassemble fragments.
pub const MAX_FRAME_BYTES: u32 = 1024 * 1024;

pub mod prelude {
    pub use crate::error::{ErrorBody, ErrorCode};
    pub use crate::model::{
        Capability, ConnectPhase, ConnectionView, DatapathView, LogLevel, LogLine, NodeId,
        NodeSource, NodeView, Notice, NoticeSeverity, ProbeResult, RunMode, SettingsPatch,
        SettingsView, Stage, StatsView, SubscriptionId, SubscriptionView, Topic,
    };
    pub use crate::protocol::{Event, Frame, Outcome, Request, RequestId, Response};
}
