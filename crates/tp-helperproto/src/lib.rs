//! Closed command set for the privileged helper.
//!
//! Tunnel operations include `Status`, `TunUp`, `TakeTunFd`, `CommitRoutes`, `TunDown`,
//! `RestoreStale` and `DiscoverPhysical`. Added on 2026-10-01, `DiscoverPhysical` reports the
//! physical interface used by the default route without changing it. The helper has no proxy
//! commands and accepts no arbitrary commands, paths or file writes. This implements the
//! privilege boundary in docs/macos.md.
//!
//! # Frame format
//!
//! As in `tp-ipc`, each JSON body has a big-endian `u32` length prefix. The length counts only the
//! body and is capped by [`tp_contract::MAX_FRAME_BYTES`]. `tp_ipc::encode` takes the daemon's
//! `Frame`, so the helper implements the same byte format for its own types. Diagnostic tools can
//! use the same framing for both protocols.
//!
//! # Command validation
//!
//! [`Request`] and [`Response`] use internally tagged Serde enums. Deserialization rejects unknown
//! `cmd` or `result` tags. This crate defines the wire vocabulary. The helper enforces the allowlist
//! for datapath executable paths at runtime.

mod bundle;
pub use bundle::AppBundle;

mod fd;
pub use fd::{recv_fd_once, send_fd};

#[cfg(target_os = "macos")]
pub mod ready;

use serde::{Deserialize, Serialize};

use tp_contract::error::{bad_request, ErrorBody};
use tp_contract::model::PhysicalUplink;
pub use tp_contract::model::{SessionRef, TunUpArgs};
use tp_contract::MAX_FRAME_BYTES;

/// Helper protocol version, independent of the daemon's PROTOCOL_VERSION.
/// Version 5 adds session-bound kill switch operations.
pub const HELPER_PROTOCOL_VERSION: u32 = 5;

/// Requests from daemon to helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    /// Handshake and status query for the helper protocol version and active session.
    Status,
    TunUp {
        args: TunUpArgs,
        owner: Option<String>,
    },
    /// The helper sends the TUN descriptor via SCM_RIGHTS after the response frame.
    TakeTunFd {
        session: SessionRef,
    },
    Protect {
        session: SessionRef,
        owner: String,
        peers: Vec<tp_contract::model::TunnelPeer>,
    },
    CheckProtection {
        owner: String,
    },
    AllowDirect {
        owner: String,
    },
    CommitRoutes {
        session: SessionRef,
    },
    TunDown {
        session: SessionRef,
    },
    /// Restore stale state left by a crash at startup.
    RestoreStale {
        state_dir: String,
    },
    /// Discover the physical uplink selected by the default route.
    /// Before TunUp, the daemon needs the actual interface name for autoOutboundsInterface and the
    /// direct outbound's sockopt.interface. Waiting for the TunUp response would be too late for
    /// configuration generation. Guessing en0 can bind the outbound to a nonexistent interface.
    /// This read-only operation queries route -n get default.
    DiscoverPhysical,
}

/// Responses from helper to daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Status {
        version: u32,
        active_session: Option<SessionRef>,
    },
    TunUp {
        session: SessionRef,
    },
    /// The descriptor follows via SCM_RIGHTS. Read the entire frame before calling [`recv_fd_once`].
    TakeTunFd {
        session: SessionRef,
    },
    Protection {
        active: bool,
    },
    /// Synchronous success without payload.
    Ok,
    /// Restored interface name, or None when no stale state existed.
    RestoreStale {
        interface: Option<String>,
    },
    PhysicalUplink(PhysicalUplink),
    /// Structured helper error response.
    /// The connection handler wraps dispatch failures in a single error response to preserve
    /// ErrorBody's code and message. This lets a client distinguish a missing session from
    /// transport failure. The wire shape is {"result":"error","error":{"code":...,"message":...}}.
    Error {
        error: ErrorBody,
    },
}

/// Encode a four-byte big-endian length followed by JSON.
pub fn encode_request(request: &Request) -> Result<Vec<u8>, ErrorBody> {
    encode_len_prefixed(request)
}

/// Decode a complete request, including its four-byte prefix. The payload length must match
/// exactly.
pub fn decode_request(bytes: &[u8]) -> Result<Request, ErrorBody> {
    decode_len_prefixed(bytes)
}

/// Encode a response frame.
pub fn encode_response(response: &Response) -> Result<Vec<u8>, ErrorBody> {
    encode_len_prefixed(response)
}

/// Decode a complete response frame.
pub fn decode_response(bytes: &[u8]) -> Result<Response, ErrorBody> {
    decode_len_prefixed(bytes)
}

fn encode_len_prefixed<T: Serialize>(value: &T) -> Result<Vec<u8>, ErrorBody> {
    let body = serde_json::to_vec(value)
        .map_err(|e| bad_request(format!("Frame serialization failed: {e}")))?;
    let len = u32::try_from(body.len()).map_err(|_| frame_too_big(body.len()))?;
    if len > MAX_FRAME_BYTES {
        return Err(frame_too_big(body.len()));
    }
    let mut bytes = Vec::with_capacity(4 + body.len());
    bytes.extend_from_slice(&len.to_be_bytes());
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

fn decode_len_prefixed<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, ErrorBody> {
    if bytes.len() < 4 {
        return Err(bad_request(format!(
            "Frame has only {} bytes. A four-byte length prefix is required.",
            bytes.len()
        )));
    }
    let len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if len > MAX_FRAME_BYTES as usize {
        return Err(frame_too_big(len));
    }
    if bytes.len() != 4 + len {
        return Err(bad_request(format!(
            "Length prefix declares {len} bytes, actual payload {} bytes. Fragmentation or trailing bytes are not allowed.",
            bytes.len() - 4
        )));
    }
    serde_json::from_slice(&bytes[4..])
        .map_err(|e| bad_request(format!("Invalid helper frame JSON: {e}")))
}

fn frame_too_big(len: usize) -> ErrorBody {
    bad_request(format!(
        "Frame size {len} exceeds the {MAX_FRAME_BYTES}-byte limit. Fragmentation is not allowed."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical() -> PhysicalUplink {
        PhysicalUplink {
            interface: "en7".into(),
            ipv4: Some("192.0.2.1".parse().unwrap()),
            ipv6: Some("fe80::1".parse().unwrap()),
        }
    }

    fn tun_up() -> Request {
        Request::TunUp {
            owner: None,
            args: TunUpArgs {
                physical: physical(),
                addresses: vec!["198.18.0.1/15".into()],
                mtu: 1420,
                bypass_routes: vec!["192.168.1.0/24".into()],
                default_routes: vec!["0.0.0.0/1".into(), "128.0.0.0/1".into()],
                dns_servers: vec!["1.1.1.1".into()],
            },
        }
    }

    #[test]
    fn every_request_roundtrips() {
        let session = SessionRef {
            id: "sess-1".into(),
            interface: "utun4".into(),
        };
        let requests = vec![
            Request::Status,
            tun_up(),
            Request::TakeTunFd {
                session: session.clone(),
            },
            Request::Protect {
                session: session.clone(),
                owner: "example".into(),
                peers: vec![tp_contract::model::TunnelPeer {
                    address: "[2001:db8::1]:443".parse().unwrap(),
                    transport: tp_contract::model::PeerTransport::Tcp,
                }],
            },
            Request::CheckProtection {
                owner: "example".into(),
            },
            Request::AllowDirect {
                owner: "example".into(),
            },
            Request::CommitRoutes {
                session: session.clone(),
            },
            Request::TunDown {
                session: session.clone(),
            },
            Request::RestoreStale {
                state_dir: "/Library/Application Support/Teleport".into(),
            },
            Request::DiscoverPhysical,
        ];
        for req in requests {
            let bytes = encode_request(&req).unwrap();
            let back = decode_request(&bytes).unwrap();
            assert_eq!(back, req, "request must round-trip unchanged");
        }
    }

    #[test]
    fn every_response_roundtrips() {
        let session = SessionRef {
            id: "sess-1".into(),
            interface: "utun4".into(),
        };
        let responses = vec![
            Response::Status {
                version: HELPER_PROTOCOL_VERSION,
                active_session: Some(session.clone()),
            },
            Response::TunUp {
                session: session.clone(),
            },
            Response::TakeTunFd {
                session: session.clone(),
            },
            Response::Ok,
            Response::RestoreStale {
                interface: Some("utun4".into()),
            },
            Response::RestoreStale { interface: None },
            Response::PhysicalUplink(physical()),
            // Preserve error codes and messages across a round trip so clients can distinguish
            // dispatch failures.
            Response::Error {
                error: ErrorBody::new(
                    tp_contract::error::ErrorCode::PermissionDenied,
                    "Peer signature verification failed",
                ),
            },
            Response::Error {
                error: ErrorBody::new(
                    tp_contract::error::ErrorCode::NotFound,
                    "No active TUN session",
                ),
            },
        ];
        for resp in responses {
            let bytes = encode_response(&resp).unwrap();
            let back = decode_response(&bytes).unwrap();
            assert_eq!(back, resp, "response must round-trip unchanged");
        }
    }

    /// Error tags are stable snake_case codes. Clients use them for branching and localization
    /// independently of human-readable messages.
    #[test]
    fn error_response_has_a_stable_wire_shape() {
        let response = Response::Error {
            error: ErrorBody::new(
                tp_contract::error::ErrorCode::Conflict,
                "Session already active",
            ),
        };
        let bytes = encode_response(&response).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes[4..]).unwrap();
        assert_eq!(json["result"], "error");
        assert_eq!(json["error"]["code"], "conflict");
        assert_eq!(json["error"]["message"], "Session already active");
        // Also decode the response and verify the round trip.
        assert_eq!(decode_response(&bytes).unwrap(), response);
    }

    /// Reject unknown commands during decode.
    #[test]
    fn unknown_command_is_rejected() {
        let body = br#"{"cmd":"run_arbitrary_binary","path":"/bin/rm"}"#;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
        bytes.extend_from_slice(body);
        let err = decode_request(&bytes).unwrap_err();
        assert_eq!(err.code, tp_contract::error::ErrorCode::InvalidRequest);
        assert!(
            err.message.contains("helper frame"),
            "error must identify the invalid frame: {}",
            err.message
        );
    }

    /// Reject payloads that exceed or fall short of their declared length.
    #[test]
    fn mismatched_length_is_rejected() {
        let body = br#"{"cmd":"status"}"#;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&((body.len() + 5) as u32).to_be_bytes()); // declare five extra bytes
        bytes.extend_from_slice(body);
        assert!(decode_request(&bytes).is_err());

        // Declare fewer bytes than supplied.
        let mut short = Vec::new();
        short.extend_from_slice(&((body.len() - 2) as u32).to_be_bytes());
        short.extend_from_slice(body);
        assert!(decode_request(&short).is_err());
    }

    /// Reject oversized frames before buffering the payload.
    #[test]
    fn oversized_frame_is_rejected() {
        let bytes = [0xFF, 0xFF, 0xFF, 0xFF, 0x00]; // declare a 4 GiB length
        let err = decode_request(&bytes).unwrap_err();
        assert!(err.message.contains("exceeds the"));
    }

    /// Reject frames too short to contain a four-byte prefix.
    #[test]
    fn truncated_header_is_rejected() {
        assert!(decode_request(&[0x00, 0x01]).is_err());
    }
}
