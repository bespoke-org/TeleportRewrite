//! Read traffic counters and test routes over Xray's private API.
//!
//! # Why StatsService?
//!
//! Physical interface counters include unrelated traffic. utun counters exist only in TUN mode, and the
//! core owns the fd, so the client cannot count packets directly. Xray maintains uplink and downlink
//! counters for both modes. The generated config enables stats, an API socket and the appropriate policy.
//!
//! # Consumers determine when to sample
//!
//! One sample() call issues one query. Periodic API queries generate their own traffic even on an idle
//! machine, and sampling during a core restart can show a misleading drop to zero.
//!
//! The daemon samples on status/stats requests and serves repeated requests within 100 ms from cache. An
//! unsuccessful sample yields None so the UI can distinguish it from zero.

mod proto;

use std::path::Path;
use std::time::Duration;

use crate::now_ms;
use bytes::Bytes;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::StatsView;

use proto::{
    decode_grpc_frame, decode_query_stats_response, decode_test_route_reply, encode_grpc_frame,
    encode_query_stats_request, encode_test_route_request, StatEntry,
};

const QUERY_STATS_URI: &str = "http://localhost/xray.app.stats.command.StatsService/QueryStats";
const TEST_ROUTE_URI: &str = "http://localhost/xray.app.router.command.RoutingService/TestRoute";

/// Exclude counters for the API inbound so polling the dashboard cannot inflate its own totals.
const API_INBOUND_TAG: &str = "api";

const CONNECT_DEADLINE: Duration = Duration::from_secs(3);
const RPC_DEADLINE: Duration = Duration::from_secs(5);
const MAX_REPLY_BYTES: usize = 4 * 1024 * 1024;

/// Unary gRPC over a single HTTP/2 connection to the core's Unix socket.
pub struct XrayClient {
    sender: h2::client::SendRequest<Bytes>,
    connection: tokio::task::JoinHandle<()>,
}

impl std::fmt::Debug for XrayClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XrayClient").finish_non_exhaustive()
    }
}

impl Drop for XrayClient {
    fn drop(&mut self) {
        self.connection.abort();
    }
}

fn io_error(message: &'static str) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, message)
}

impl XrayClient {
    pub async fn connect(socket: &Path) -> Result<Self, ErrorBody> {
        let connect = async {
            let stream = tokio::net::UnixStream::connect(socket)
                .await
                .map_err(|_| io_error("Could not connect to Xray API"))?;
            h2::client::handshake(stream)
                .await
                .map_err(|_| io_error("Xray API handshake failed"))
        };
        let (sender, connection) = tokio::time::timeout(CONNECT_DEADLINE, connect)
            .await
            .map_err(|_| io_error("Timed out connecting to Xray API"))??;
        let connection = tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Self { sender, connection })
    }

    /// Exclude both direct outbounds. Compare the session's exact IP tag, since
    /// a proxy group member could have the same suffix.
    pub async fn sample(&self, direct_ip_tag: &str) -> Result<StatsView, ErrorBody> {
        let reply = self
            .unary(QUERY_STATS_URI, encode_query_stats_request(""))
            .await?;
        let entries = decode_query_stats_response(decode_grpc_frame(&reply)?)?;
        let (uplink_bytes, downlink_bytes) = fold_traffic(&entries, direct_ip_tag);
        Ok(StatsView {
            uplink_bytes,
            downlink_bytes,
            sampled_at_ms: now_ms(),
            // A valid zero means no traffic. A failed sample returns Err, which the daemon presents as
            // stats: None.
        })
    }

    /// Ask Xray which outbound it would select for TLS over TCP/443.
    pub async fn test_route(&self, inbound: &str, domain: &str) -> Result<String, ErrorBody> {
        let request = encode_test_route_request(inbound, domain);
        let reply = self.unary(TEST_ROUTE_URI, request).await?;
        decode_test_route_reply(decode_grpc_frame(&reply)?)
    }

    async fn unary(&self, uri: &'static str, payload: Vec<u8>) -> Result<Vec<u8>, ErrorBody> {
        // Bound the entire call, including flow control and trailers, not each chunk.
        tokio::time::timeout(RPC_DEADLINE, self.request(uri, payload))
            .await
            .map_err(|_| io_error("Xray API request timed out"))?
    }

    async fn request(&self, uri: &'static str, payload: Vec<u8>) -> Result<Vec<u8>, ErrorBody> {
        // Neither the peer's gRPC message nor its HTTP/2 errors are safe to forward.
        let failed = |_| io_error("Xray API request failed");
        let request = http::Request::post(uri)
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(())
            .map_err(|_| io_error("Invalid Xray API request"))?;
        let mut sender = self.sender.clone().ready().await.map_err(failed)?;
        let (response, mut body_tx) = sender.send_request(request, false).map_err(failed)?;
        body_tx
            .send_data(Bytes::from(encode_grpc_frame(&payload)), true)
            .map_err(failed)?;
        let response = response.await.map_err(failed)?;
        let status = response.headers().get("grpc-status");
        if response.status() != http::StatusCode::OK || status.is_some_and(|s| s != "0") {
            return Err(io_error("Xray API rejected the request"));
        }
        let mut success = status.is_some();
        let mut body = response.into_body();
        let mut buf = Vec::new();
        while let Some(chunk) = body.data().await {
            let chunk = chunk.map_err(failed)?;
            if buf.len() + chunk.len() > MAX_REPLY_BYTES {
                return Err(io_error("Xray API response is too large"));
            }
            buf.extend_from_slice(&chunk);
            body.flow_control()
                .release_capacity(chunk.len())
                .map_err(failed)?;
        }
        if let Some(trailers) = body.trailers().await.map_err(failed)? {
            success = trailers.get("grpc-status").is_some_and(|s| s == "0");
        }
        if !success {
            return Err(io_error("Xray API did not confirm success"));
        }
        Ok(buf)
    }
}

/// Aggregate counters into uplink and downlink bytes.
///
/// Groups keep their own member tags. Count all proxies and exclude the local API and direct route.
///
/// Discard unknown names or flow directions before creating entries so they cannot appear as zero-byte
/// links.
fn fold_traffic(entries: &[StatEntry], direct_ip_tag: &str) -> (u64, u64) {
    let mut uplink = 0u64;
    let mut downlink = 0u64;
    for entry in entries {
        let Some(parts) = parse_traffic_counter(&entry.name) else {
            continue;
        };
        let counted = match parts.direction {
            "inbound" => parts.tag != API_INBOUND_TAG,
            "outbound" => parts.tag != direct_ip_tag && !matches!(parts.tag, "direct" | "api"),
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
        let (up, down) = fold_traffic(
            &[
                stat("inbound>>>socks>>>traffic>>>downlink", 64 * 1024),
                stat("inbound>>>socks>>>traffic>>>uplink", 300),
            ],
            "session-direct-ip",
        );
        assert_eq!(down, 64 * 1024);
        assert_eq!(up, 300);
    }

    /// Include single-node and group member counters.
    #[test]
    fn sums_socks_inbound_and_node_outbound() {
        let (up, down) = fold_traffic(
            &[
                stat("inbound>>>socks>>>traffic>>>downlink", 100),
                stat("outbound>>>pool-1>>>traffic>>>downlink", 100),
                stat("inbound>>>socks>>>traffic>>>uplink", 10),
                stat("outbound>>>node-abc>>>traffic>>>uplink", 12),
            ],
            "session-direct-ip",
        );
        assert_eq!(down, 200);
        assert_eq!(up, 22);
    }

    /// Exclude queries to our own API inbound so idle traffic is not overstated.
    #[test]
    fn excludes_the_api_inbound_and_non_node_outbounds() {
        let (up, down) = fold_traffic(
            &[
                stat("inbound>>>api>>>traffic>>>downlink", 999),
                stat("inbound>>>api>>>traffic>>>uplink", 999),
                stat("outbound>>>direct>>>traffic>>>downlink", 500),
                stat("outbound>>>session-direct-ip>>>traffic>>>downlink", 500),
                stat("outbound>>>member-direct-ip>>>traffic>>>uplink", 9),
                stat("outbound>>>api>>>traffic>>>uplink", 500),
                stat("inbound>>>socks>>>traffic>>>downlink", 7),
            ],
            "session-direct-ip",
        );
        assert_eq!(down, 7, "only actual links should count");
        assert_eq!(up, 9);
    }

    #[test]
    fn unknown_flow_and_malformed_names_are_dropped_whole() {
        let (up, down) = fold_traffic(
            &[
                stat("inbound>>>socks>>>traffic>>>sideways", 500),
                stat("inbound>>>socks>>>traffic", 500),
                stat("inbound>>>>>traffic>>>uplink", 500),
                stat("user>>>a>>>traffic>>>uplink", 500),
                stat("outbound>>>node-a>>>traffic>>>downlink>>>extra", 500),
                stat("", 500),
            ],
            "session-direct-ip",
        );
        assert_eq!((up, down), (0, 0));
    }

    #[test]
    fn negative_values_are_clamped_instead_of_wrapping() {
        let (_, down) = fold_traffic(
            &[stat("inbound>>>socks>>>traffic>>>downlink", -1)],
            "session-direct-ip",
        );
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

    #[tokio::test]
    async fn stats_and_routes_share_a_unix_connection_and_reject_failed_trailers() {
        let socket =
            std::env::temp_dir().join(format!("tp-grpc-{}-{}", std::process::id(), now_ms()));
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let client = XrayClient::connect(&socket).await.unwrap();
        std::fs::remove_file(&socket).unwrap();
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut connection = h2::server::handshake(stream).await.unwrap();
            for (uri, status, reply) in [
                (QUERY_STATS_URI, "0", &b""[..]),
                (TEST_ROUTE_URI, "0", b"\x3a\x09site.test\x62\x06direct"),
                (TEST_ROUTE_URI, "7", b"\x62\x06direct"),
            ] {
                let (req, mut respond) = connection.accept().await.unwrap().unwrap();
                assert_eq!(req.uri(), uri);
                assert_eq!(req.method(), http::Method::POST);
                assert_eq!(req.headers()["te"], "trailers");
                let mut tx = respond
                    .send_response(http::Response::new(()), false)
                    .unwrap();
                tx.send_data(encode_grpc_frame(reply).into(), false)
                    .unwrap();
                let mut trailers = http::HeaderMap::new();
                trailers.insert("grpc-status", status.parse().unwrap());
                trailers.insert("grpc-message", "private-example".parse().unwrap());
                tx.send_trailers(trailers).unwrap();
            }
            // Poll the connection to flush the final response.
            let _ = connection.accept().await;
        };
        let requests = async move {
            let stats = client.sample("session-direct-ip").await.unwrap();
            assert_eq!(stats.uplink_bytes, 0);
            let tag = client.test_route("tun", "site.test").await.unwrap();
            assert_eq!(tag, "direct");
            let error = client.test_route("tun", "site.test").await.unwrap_err();
            assert_eq!(error.code, ErrorCode::Io);
            assert!(error.detail.is_none());
            assert!(!error.message.contains("private-example"));
            assert!(!error.message.contains("site.test"));
        };
        tokio::join!(server, requests);
    }

    /// connect must fail when the API is unreachable instead of producing a client that fails only at
    /// sample time.
    #[tokio::test]
    async fn connect_fails_when_nothing_listens() {
        let err = XrayClient::connect(Path::new("/dev/null/no-xray.sock"))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Io);
    }
}
