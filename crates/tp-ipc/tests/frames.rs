//! Frame codec tests: big-endian length prefix, maximum size and fragment rejection.

use tp_contract::error::ErrorCode;
use tp_contract::model::{ConnectionView, LogLevel, LogLine};
use tp_contract::protocol::{Event, Frame, Outcome, Request, Response};
use tp_contract::MAX_FRAME_BYTES;
use tp_ipc::{decode, encode};

fn log_frame(seq: u64, message: &str) -> Frame {
    Frame::event(
        seq,
        Event::Log {
            line: LogLine {
                ts_ms: 1,
                level: LogLevel::Info,
                target: "tp-ipc-test".to_string(),
                message: message.to_string(),
            },
        },
    )
}

fn samples() -> Vec<Frame> {
    vec![
        Frame::request(1, Request::Status),
        Frame::response(2, Outcome::ok(Response::Status(ConnectionView::default()))),
        Frame::event(
            3,
            Event::State {
                view: ConnectionView::default(),
            },
        ),
        log_frame(4, "hello 🌍"),
    ]
}

#[test]
fn encode_decode_roundtrip_keeps_frame_identical() {
    for frame in samples() {
        let bytes = encode(&frame).unwrap();
        // The four-byte big-endian length counts only the payload.
        assert!(bytes.len() > 4);
        let declared = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        assert_eq!(declared as usize, bytes.len() - 4);
        assert_eq!(decode(&bytes).unwrap(), frame);
    }
}

#[test]
fn oversized_frame_is_rejected_at_encode_time() {
    let huge = LogLine {
        ts_ms: 1,
        level: LogLevel::Info,
        target: "t".to_string(),
        message: "x".repeat(MAX_FRAME_BYTES as usize),
    };
    let error = encode(&Frame::event(1, Event::Log { line: huge })).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
    assert!(
        error.message.contains("Fragmentation is not allowed"),
        "{}",
        error.message
    );
}

#[test]
fn oversized_declared_length_is_rejected_without_reading_body() {
    // Declare 1 MiB + 1. The size limit must be checked before reading even a two-byte payload.
    let bytes = [0x00, 0x10, 0x00, 0x01, b'{', b'}'];
    assert_eq!(bytes.len(), 6);
    let error = decode(&bytes).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
}

#[test]
fn partial_or_extra_bytes_are_rejected() {
    let frame = encode(&samples()[0]).unwrap();

    let mut truncated = frame.clone();
    truncated.pop();
    assert!(
        decode(&truncated).is_err(),
        "missing payload bytes must be rejected"
    );

    let mut extended = frame.clone();
    extended.push(0);
    assert!(
        decode(&extended).is_err(),
        "trailing bytes must be rejected"
    );

    assert!(
        decode(&frame[..2]).is_err(),
        "truncated length prefix must be rejected"
    );
    assert!(decode(&[]).is_err());
}

#[test]
fn valid_length_but_invalid_json_is_rejected() {
    let body = b"{{";
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(body);
    let error = decode(&bytes).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
}
