//! Error model with an exhaustive set of failure categories. No automatic recovery categories.

use serde::{Deserialize, Serialize};

/// Each variant names a specific failure that callers can explain and act on; there is no catch-all Other.
///
/// Adding automatic retry, alternate paths or degraded operation would require an explicit change to this
/// enum and code review.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Malformed request, out-of-range value, missing field or protocol version mismatch.
    InvalidRequest,
    /// Unknown object, such as a node or subscription ID.
    NotFound,
    /// The current state precludes the operation, such as switching while disconnected.
    Conflict,
    /// Permission denied by the helper or socket.
    PermissionDenied,
    /// Xray is missing or cannot execute.
    DatapathUnavailable,
    /// Xray rejected its generated configuration during `xray run -test`.
    ConfigInvalid,
    /// The core exited before readiness. Report the exit as the outcome.
    CoreExitedEarly,
    /// Privileged helper unavailable, incompatible, or refusing the handshake.
    HelperUnavailable,
    /// The daemon did not advertise this capability in `DaemonHello.capabilities`.
    ///
    /// Use this only for an unimplemented capability. A failed attempt must report its specific error code.
    Unsupported,
    /// System I/O failure.
    Io,
    /// Internal invariant violation. Log this error.
    Internal,
}

impl ErrorCode {
    /// Stable wire identifier used by the UI for localization independently of the display message.
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidRequest => "invalid_request",
            ErrorCode::NotFound => "not_found",
            ErrorCode::Conflict => "conflict",
            ErrorCode::PermissionDenied => "permission_denied",
            ErrorCode::DatapathUnavailable => "datapath_unavailable",
            ErrorCode::ConfigInvalid => "config_invalid",
            ErrorCode::CoreExitedEarly => "core_exited_early",
            ErrorCode::HelperUnavailable => "helper_unavailable",
            ErrorCode::Unsupported => "unsupported",
            ErrorCode::Io => "io",
            ErrorCode::Internal => "internal",
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A failure with a user-facing `message` and optional structured diagnostic `detail`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

impl ErrorBody {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: serde_json::Value) -> Self {
        self.detail = Some(detail);
        self
    }
}

impl std::fmt::Display for ErrorBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ErrorBody {}

/// Convenience constructor for invalid requests. Keep call sites simple so errors can be propagated without
/// unwrap.
pub fn bad_request(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidRequest, message)
}

/// Xray itself is missing or unusable. Other datapath errors can be network failures.
pub fn xray_unavailable(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::DatapathUnavailable, message)
        .with_detail(serde_json::json!({"reason": "xray_unavailable"}))
}

pub fn not_found(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::NotFound, message)
}

/// Use only when the daemon omits the relevant `Capability`. Report failures of supported operations with
/// their specific error codes.
pub fn unsupported(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Unsupported, message)
}

pub fn conflict(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Conflict, message)
}

pub fn internal(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Internal, message)
}
