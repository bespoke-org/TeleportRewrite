//! Protobuf codec and gRPC framing for the two Xray StatsService.QueryStats messages.
//!
//! This single unary RPC has few fields. A small codec with byte-level tests avoids tonic/prost's build.rs,
//! protoc and version coupling.
//!
//! ```text
//! QueryStatsRequest  { string pattern = 1; bool reset = 2; }
//! QueryStatsResponse { repeated Stat stat = 1; }
//! Stat               { string name = 1; int64 value = 2; }
//! ```

use tp_contract::error::{ErrorBody, ErrorCode};

/// One counter name (for example inbound>>>socks>>>traffic>>>downlink) and its raw value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatEntry {
    pub name: String,
    pub value: i64,
}

fn malformed(message: impl Into<String>) -> ErrorBody {
    // Classify malformed peer data as Io. Internal denotes a violated local invariant and would misidentify
    // the source.
    ErrorBody::new(ErrorCode::Io, message)
}

fn put_varint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            return;
        }
    }
}

/// Write a length-delimited field (wire type 2).
fn put_bytes(field: u32, data: &[u8], out: &mut Vec<u8>) {
    put_varint(u64::from(field) << 3 | 2, out);
    put_varint(data.len() as u64, out);
    out.extend_from_slice(data);
}

/// Read a varint and return (value, next index).
fn read_varint(buf: &[u8], mut i: usize) -> Result<(u64, usize), ErrorBody> {
    let mut value = 0u64;
    let mut shift = 0u32;
    loop {
        let Some(&byte) = buf.get(i) else {
            return Err(malformed("Truncated protobuf varint"));
        };
        i += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok((value, i));
        }
        shift += 7;
        if shift >= 64 {
            return Err(malformed("Protobuf varint exceeds 64 bits"));
        }
    }
}

enum FieldValue {
    Varint(u64),
    Bytes(Vec<u8>),
}

/// Read all message fields in order.
fn read_fields(buf: &[u8]) -> Result<Vec<(u32, FieldValue)>, ErrorBody> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < buf.len() {
        let (key, next) = read_varint(buf, i)?;
        i = next;
        let field = (key >> 3) as u32;
        let wire = (key & 0x7) as u8;
        match wire {
            0 => {
                let (v, next) = read_varint(buf, i)?;
                i = next;
                out.push((field, FieldValue::Varint(v)));
            }
            2 => {
                let (len, next) = read_varint(buf, i)?;
                i = next;
                let len = len as usize;
                let end = i
                    .checked_add(len)
                    .filter(|e| *e <= buf.len())
                    .ok_or_else(|| malformed("Protobuf field length out of bounds"))?;
                out.push((field, FieldValue::Bytes(buf[i..end].to_vec())));
                i = end;
            }
            // Only the two expected wire types are supported. Reject other types rather than reading
            // misaligned counters.
            other => return Err(malformed(format!("Unsupported protobuf wire type {other}"))),
        }
    }
    Ok(out)
}

/// Build QueryStatsRequest. An empty pattern selects all counters.
///
/// Always set reset to false. Reading statistics must not reset the user's traffic totals.
pub fn encode_query_stats_request(pattern: &str) -> Vec<u8> {
    let mut out = Vec::new();
    if !pattern.is_empty() {
        put_bytes(1, pattern.as_bytes(), &mut out);
    }
    out
}

/// Decode QueryStatsResponse.
pub fn decode_query_stats_response(buf: &[u8]) -> Result<Vec<StatEntry>, ErrorBody> {
    let mut stats = Vec::new();
    for (field, value) in read_fields(buf)? {
        if field != 1 {
            continue; // Skip unknown fields per the protobuf convention.
        }
        let FieldValue::Bytes(stat) = value else {
            return Err(malformed("Stat field must have length-delimited wire type"));
        };
        let mut name = String::new();
        let mut val = 0i64;
        for (f, v) in read_fields(&stat)? {
            match (f, v) {
                (1, FieldValue::Bytes(b)) => name = String::from_utf8_lossy(&b).into_owned(),
                (2, FieldValue::Varint(n)) => val = n as i64,
                _ => {}
            }
        }
        // Discard unnamed entries because they cannot be traced to a counter.
        if !name.is_empty() {
            stats.push(StatEntry { name, value: val });
        }
    }
    Ok(stats)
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
            &[0x08, 1][..],         // wrong wire type for a stat
            &[0x0a, 3, 0x0a, 1],    // truncated entry
            &[0x0a, 2, 0x10, 0x80], // truncated value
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
