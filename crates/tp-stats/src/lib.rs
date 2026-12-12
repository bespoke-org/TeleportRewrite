//! tp-stats reads actual traffic counters from Xray's StatsService.
//!
//! # Why StatsService?
//!
//! Physical interface counters include unrelated traffic. utun counters exist only in TUN mode, and the
//! core owns the fd, so the client cannot count packets directly. Xray maintains uplink and downlink
//! counters for both modes. The generated config enables stats, an API inbound and the appropriate policy.
//!
//! # Consumers determine when to sample
//!
//! One sample() call issues one query. Periodic API queries generate their own traffic even on an idle
//! machine, and sampling during a core restart can show a misleading drop to zero.
//!
//! The daemon samples on status/stats requests and serves repeated requests within 100 ms from cache. An
//! unsuccessful sample yields None so the UI can distinguish it from zero.

mod proto;

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::StatsView;

use proto::{
    decode_grpc_frame, decode_query_stats_response, encode_grpc_frame, encode_query_stats_request,
    StatEntry,
};

/// Fully qualified StatsService method name.
const QUERY_STATS_PATH: &str = "/xray.app.stats.command.StatsService/QueryStats";

/// Exclude counters for the API inbound so polling the dashboard cannot inflate its own totals.
const API_INBOUND_TAG: &str = "api";

/// tp-xrayconf generates node-<NodeId> outbound tags. Include only this prefix because direct and api
/// traffic does not traverse the tunnel.
const NODE_OUTBOUND_PREFIX: &str = "node-";

/// Separate failure deadlines for the TCP/HTTP2 handshake and the query. Report timeouts without retrying.
const CONNECT_DEADLINE: Duration = Duration::from_secs(3);
const SAMPLE_DEADLINE: Duration = Duration::from_secs(5);

/// An h2c client connected to the core's API inbound.
///
/// connect() performs the TCP and HTTP/2 handshake. Success means the StatsService transport is ready now;
/// failures should not be deferred until sampling.
pub struct StatsClient {
    /// send_request needs mutable access while sample takes a shared reference.
    sender: tokio::sync::Mutex<h2::client::SendRequest<Bytes>>,
    authority: String,
    /// Keep driving the HTTP/2 connection for requests to complete. Retain its task handle to clean it up
    /// when the client is dropped.
    connection: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for StatsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatsClient")
            .field("authority", &self.authority)
            .finish_non_exhaustive()
    }
}

impl Drop for StatsClient {
    fn drop(&mut self) {
        self.connection.abort();
    }
}

fn io_error(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, message)
}

impl StatsClient {
    /// Connect to the core API using cleartext HTTP/2 (h2c).
    pub async fn connect(api_addr: SocketAddr) -> Result<Self, ErrorBody> {
        let stream =
            tokio::time::timeout(CONNECT_DEADLINE, tokio::net::TcpStream::connect(api_addr))
                .await
                .map_err(|_| {
                    io_error(format!(
                        "Timed out connecting to API inbound {api_addr} after {CONNECT_DEADLINE:?}"
                    ))
                })?
                .map_err(|e| {
                    io_error(format!("Failed to connect to API inbound {api_addr}: {e}"))
                })?;
        // Disable Nagle's algorithm to reduce round-trip latency for small stats messages.
        let _ = stream.set_nodelay(true);

        let (sender, connection) =
            tokio::time::timeout(CONNECT_DEADLINE, h2::client::handshake(stream))
                .await
                .map_err(|_| io_error(format!("HTTP/2 handshake with {api_addr} timed out")))?
                .map_err(|e| io_error(format!("HTTP/2 handshake with {api_addr} failed: {e}")))?;

        let connection = tokio::spawn(async move {
            // Session closure is expected when the core stops. A subsequent sample reports any resulting
            // failure.
            let _ = connection.await;
        });

        Ok(Self {
            sender: tokio::sync::Mutex::new(sender),
            authority: api_addr.to_string(),
            connection,
        })
    }

    /// Query all counters and aggregate uplink/downlink bytes.
    pub async fn sample(&self) -> Result<StatsView, ErrorBody> {
        let entries = self.query().await?;
        let (uplink_bytes, downlink_bytes) = fold_traffic(&entries);
        Ok(StatsView {
            uplink_bytes,
            downlink_bytes,
            sampled_at_ms: now_ms(),
            // A valid zero means no traffic. A failed sample returns Err, which the daemon presents as
            // stats: None.
        })
    }

    async fn query(&self) -> Result<Vec<StatEntry>, ErrorBody> {
        let mut sender = self.sender.lock().await;

        let request = http::Request::builder()
            .method(http::Method::POST)
            .uri(format!("http://{}{QUERY_STATS_PATH}", self.authority))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(())
            .map_err(|e| io_error(format!("Failed to construct StatsService request: {e}")))?;

        let (response, mut body_tx) = sender
            .send_request(request, false)
            .map_err(|e| io_error(format!("Failed to send StatsService request: {e}")))?;

        body_tx
            .send_data(
                Bytes::from(encode_grpc_frame(&encode_query_stats_request(""))),
                true,
            )
            .map_err(|e| io_error(format!("Failed to send StatsService request body: {e}")))?;

        let response = tokio::time::timeout(SAMPLE_DEADLINE, response)
            .await
            .map_err(|_| {
                io_error(format!(
                    "Timed out waiting for StatsService response after {SAMPLE_DEADLINE:?}"
                ))
            })?
            .map_err(|e| io_error(format!("Failed to receive StatsService response: {e}")))?;

        if response.status() != http::StatusCode::OK {
            return Err(io_error(format!(
                "StatsService returned HTTP {}",
                response.status()
            )));
        }

        let mut body = response.into_body();
        let mut buf: Vec<u8> = Vec::new();
        loop {
            let chunk = tokio::time::timeout(SAMPLE_DEADLINE, body.data())
                .await
                .map_err(|_| io_error("Timed out reading StatsService response body"))?;
            match chunk {
                Some(chunk) => buf.extend_from_slice(&chunk.map_err(|e| {
                    io_error(format!("Failed to read StatsService response body: {e}"))
                })?),
                None => break,
            }
        }

        // On error, gRPC puts status in trailers, usually with an empty frame. Frame decoding reports
        // failure instead of treating empty data as success.
        decode_query_stats_response(decode_grpc_frame(&buf)?)
    }
}

/// Aggregate counters into uplink and downlink bytes.
///
/// Include inbound counters except our own API ([`API_INBOUND_TAG`]) and outgoing node- tags. Exclude
/// direct and api outbounds.
///
/// Discard unknown names or flow directions before creating entries so they cannot appear as zero-byte
/// links.
fn fold_traffic(entries: &[StatEntry]) -> (u64, u64) {
    let mut uplink = 0u64;
    let mut downlink = 0u64;
    for entry in entries {
        let Some(parts) = parse_traffic_counter(&entry.name) else {
            continue;
        };
        let counted = match parts.direction {
            "inbound" => parts.tag != API_INBOUND_TAG,
            "outbound" => parts.tag.starts_with(NODE_OUTBOUND_PREFIX),
            _ => false,
        };
        if !counted {
            continue;
        }
        // Clamp unexpected negative values to zero to avoid unsigned wraparound.
        let value = entry.value.max(0) as u64;
        match parts.flow {
            "uplink" => uplink = uplink.saturating_add(value),
            "downlink" => downlink = downlink.saturating_add(value),
            _ => continue,
        }
    }
    (uplink, downlink)
}

/// Counter name components. Keep parsing in one place so format changes cannot silently zero individual
/// counters.
struct CounterParts<'a> {
    direction: &'a str,
    tag: &'a str,
    flow: &'a str,
}

/// Parse a name such as inbound>>>socks>>>traffic>>>uplink.
fn parse_traffic_counter(name: &str) -> Option<CounterParts<'_>> {
    let mut parts = name.split(">>>");
    let (Some(direction), Some(tag), Some("traffic"), Some(flow), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return None;
    };
    if direction != "inbound" && direction != "outbound" {
        return None;
    }
    // Reject empty tags so malformed names cannot accumulate in one unnamed counter.
    if tag.is_empty() {
        return None;
    }
    Some(CounterParts {
        direction,
        tag,
        flow,
    })
}

/// Epoch milliseconds, clamped to at least 1 for the sampled_at_ms contract.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
        .max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(name: &str, value: i64) -> StatEntry {
        StatEntry {
            name: name.into(),
            value,
        }
    }

    /// Inbound downlink corresponds to the user's download, matching StatsView.
    #[test]
    fn downlink_is_download_and_uplink_is_upload() {
        let (up, down) = fold_traffic(&[
            stat("inbound>>>socks>>>traffic>>>downlink", 64 * 1024),
            stat("inbound>>>socks>>>traffic>>>uplink", 300),
        ]);
        assert_eq!(down, 64 * 1024);
        assert_eq!(up, 300);
    }

    /// Sum inbound>>>socks and outbound>>>node-* as specified.
    #[test]
    fn sums_socks_inbound_and_node_outbound() {
        let (up, down) = fold_traffic(&[
            stat("inbound>>>socks>>>traffic>>>downlink", 100),
            stat("outbound>>>node-abc>>>traffic>>>downlink", 100),
            stat("inbound>>>socks>>>traffic>>>uplink", 10),
            stat("outbound>>>node-abc>>>traffic>>>uplink", 12),
        ]);
        assert_eq!(down, 200);
        assert_eq!(up, 22);
    }

    /// Exclude queries to our own API inbound so idle traffic is not overstated.
    #[test]
    fn excludes_the_api_inbound_and_non_node_outbounds() {
        let (up, down) = fold_traffic(&[
            stat("inbound>>>api>>>traffic>>>downlink", 999),
            stat("inbound>>>api>>>traffic>>>uplink", 999),
            stat("outbound>>>direct>>>traffic>>>downlink", 500),
            stat("outbound>>>api>>>traffic>>>uplink", 500),
            stat("inbound>>>socks>>>traffic>>>downlink", 7),
        ]);
        assert_eq!(down, 7, "only actual links should count");
        assert_eq!(up, 0);
    }

    #[test]
    fn unknown_flow_and_malformed_names_are_dropped_whole() {
        let (up, down) = fold_traffic(&[
            stat("inbound>>>socks>>>traffic>>>sideways", 500),
            stat("inbound>>>socks>>>traffic", 500),
            stat("inbound>>>>>traffic>>>uplink", 500),
            stat("user>>>a>>>traffic>>>uplink", 500),
            stat("outbound>>>node-a>>>traffic>>>downlink>>>extra", 500),
            stat("", 500),
        ]);
        assert_eq!((up, down), (0, 0));
    }

    #[test]
    fn negative_values_are_clamped_instead_of_wrapping() {
        let (_, down) = fold_traffic(&[stat("inbound>>>socks>>>traffic>>>downlink", -1)]);
        assert_eq!(down, 0);
    }

    #[test]
    fn sampled_at_is_a_real_nonzero_clock() {
        let ms = now_ms();
        assert!(
            ms > 1_700_000_000_000,
            "expected epoch milliseconds rather than a counter: {ms}"
        );
    }

    /// connect must fail when the API is unreachable instead of producing a client that fails only at
    /// sample time.
    #[tokio::test]
    async fn connect_fails_when_nothing_listens() {
        let err = StatsClient::connect("127.0.0.1:1".parse().unwrap())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Io);
    }
}
