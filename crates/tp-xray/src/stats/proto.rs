//! Xray StatsService.QueryStats messages and unary gRPC framing.

use prost::Message;
use tp_contract::error::{ErrorBody, ErrorCode};

// Omit reset (field 2) so reading counters never clears them.
#[derive(Message)]
struct QueryStatsRequest {
    #[prost(string, tag = "1")]
    pattern: String,
}

#[derive(Message)]
struct QueryStatsResponse {
    #[prost(message, repeated, tag = "1")]
    stats: Vec<StatEntry>,
}

#[derive(PartialEq, Message)]
pub struct StatEntry {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(int64, tag = "2")]
    pub value: i64,
}

fn malformed(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, message)
}

pub fn encode_query_stats_request(pattern: &str) -> Vec<u8> {
    QueryStatsRequest {
        pattern: pattern.to_owned(),
    }
    .encode_to_vec()
}

pub fn decode_query_stats_response(buf: &[u8]) -> Result<Vec<StatEntry>, ErrorBody> {
    let mut reply =
        QueryStatsResponse::decode(buf).map_err(|_| malformed("Malformed StatsService reply"))?;
    reply.stats.retain(|entry| !entry.name.is_empty());
    Ok(reply.stats)
}

/// gRPC framing: compression flag (1 byte), big-endian length (4 bytes), then payload.
pub fn encode_grpc_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.push(0); // Uncompressed
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Decode the first message in the response body and ignore trailing bytes.
pub fn decode_grpc_frame(buf: &[u8]) -> Result<&[u8], ErrorBody> {
    if buf.len() < 5 {
        return Err(malformed(format!(
            "gRPC response is only {} bytes, too short for a frame header",
            buf.len()
        )));
    }
    if buf[0] != 0 {
        return Err(malformed("Compressed gRPC responses are unsupported"));
    }
    let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
    let end = 5usize
        .checked_add(len)
        .filter(|e| *e <= buf.len())
        .ok_or_else(|| {
            malformed(format!(
                "gRPC frame declares {len} bytes but only {} are available",
                buf.len() - 5
            ))
        })?;
    Ok(&buf[5..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_request_is_empty_for_all_pattern() {
        assert!(encode_query_stats_request("").is_empty());
    }

    #[test]
    fn query_request_encodes_a_pattern() {
        // field 1, wire 2, len 3, "abc"
        assert_eq!(
            encode_query_stats_request("abc"),
            vec![0x0a, 0x03, b'a', b'b', b'c']
        );
    }

    /// Captured response prefix from the original repository's real core sample:
    /// Stat{name:"outbound>>>api>>>traffic>>>uplink"} omits its zero value.
    #[test]
    fn decodes_a_real_response_prefix() {
        let raw: Vec<u8> = vec![
            0x0a, 0x23, 0x0a, 0x21, b'o', b'u', b't', b'b', b'o', b'u', b'n', b'd', b'>', b'>',
            b'>', b'a', b'p', b'i', b'>', b'>', b'>', b't', b'r', b'a', b'f', b'f', b'i', b'c',
            b'>', b'>', b'>', b'u', b'p', b'l', b'i', b'n', b'k',
        ];
        let stats = decode_query_stats_response(&raw).unwrap();
        assert_eq!(
            stats,
            vec![StatEntry {
                name: "outbound>>>api>>>traffic>>>uplink".into(),
                value: 0
            }]
        );
    }

    #[test]
    fn decodes_a_nonzero_value() {
        let raw: Vec<u8> = vec![
            0x0a, 0x26, 0x0a, 0x22, b'i', b'n', b'b', b'o', b'u', b'n', b'd', b'>', b'>', b'>',
            b'a', b'p', b'i', b'>', b'>', b'>', b't', b'r', b'a', b'f', b'f', b'i', b'c', b'>',
            b'>', b'>', b'd', b'o', b'w', b'n', b'l', b'i', b'n', b'k', 0x10, 0x36,
        ];
        let stats = decode_query_stats_response(&raw).unwrap();
        assert_eq!(stats[0].name, "inbound>>>api>>>traffic>>>downlink");
        assert_eq!(stats[0].value, 54);
    }

    #[test]
    fn decodes_multiple_counters_and_skips_unknown_fields_and_unnamed_entries() {
        let reply = [
            0x18, 1, // unknown response field
            0x0a, 8, 0x0a, 1, b'a', 0x10, 0xac, 2, 0x18, 1, // a = 300, extra field
            0x0a, 2, 0x10, 9, // no name
            0x0a, 14, 0x0a, 1, b'b', 0x10, // b = -1 as an int64
            0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1,
        ];
        let stats = decode_query_stats_response(&reply).unwrap();
        assert_eq!(stats.len(), 2);
        assert_eq!((stats[0].name.as_str(), stats[0].value), ("a", 300));
        assert_eq!((stats[1].name.as_str(), stats[1].value), ("b", -1));
    }

    #[test]
    fn malformed_counters_are_io_errors() {
        for reply in [
            &[0x08, 1][..],            // wrong wire type for a stat
            &[0x0a, 3, 0x0a, 1],       // truncated entry
            &[0x0a, 2, 0x10, 0x80],    // truncated value
            &[0x0a, 3, 0x0a, 1, 0xff], // invalid UTF-8 in the counter name
        ] {
            let error = decode_query_stats_response(reply).unwrap_err();
            assert_eq!(error.code, ErrorCode::Io);
        }
    }

    #[test]
    fn grpc_frame_roundtrip() {
        let framed = encode_grpc_frame(b"hello");
        assert_eq!(&framed[..5], &[0, 0, 0, 0, 5]);
        assert_eq!(decode_grpc_frame(&framed).unwrap(), b"hello");
    }

    #[test]
    fn grpc_frame_rejects_truncated_and_compressed() {
        assert!(decode_grpc_frame(&[0u8, 0, 0, 0, 5, 1, 2]).is_err());
        assert!(decode_grpc_frame(&[0u8, 0, 0]).is_err());
        assert!(decode_grpc_frame(&[1u8, 0, 0, 0, 0]).is_err());
    }
}
