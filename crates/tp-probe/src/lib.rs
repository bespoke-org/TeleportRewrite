//! tp-probe measures time to first byte (TTFB).
//!
//! # Why measure an HTTP response?
//!
//! ICMP latency says little about fetching a page through a proxy. A first-byte measurement reflects
//! request delivery, proxy forwarding and the destination response. Connection and encryption setup also
//! matter for the overall probe.
//!
//! # Routing probes through a specific node
//!
//! A SOCKS inbound cannot choose an outbound per request. `tp_xrayconf::generate_probe` builds a separate
//! temporary core configuration with one local SOCKS port and routing rule per node. Send the JSON
//! to the core on stdin, then send an HTTP GET through the corresponding port.
//!
//! The probe leaves the user's active instance and configuration alone.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tp_contract::error::{bad_request, ErrorBody, ErrorCode};
use tp_contract::model::now_ms;
use tp_contract::model::{NodeId, ProbeResult};

/// Default target: Cloudflare's generate_204 endpoint, which returns an empty body.
///
/// The daemon can substitute a loopback origin for tests and offline use. Requests still traverse the node
/// being tested.
pub const DEFAULT_PROBE_URL: &str = "http://cp.cloudflare.com/generate_204";

/// Deadline for one node, including connection, handshake, request and first byte.
pub const PROBE_DEADLINE: Duration = Duration::from_secs(5);

/// Deadline for temporary core readiness.
const READY_DEADLINE: Duration = Duration::from_secs(10);

/// One node ID and its dedicated local SOCKS port.
#[derive(Debug, Clone)]
pub struct ProbeTarget {
    pub node_id: NodeId,
    pub socks_addr: SocketAddr,
}

/// Inputs for a batch of probes.
#[derive(Debug, Clone)]
pub struct ProbePlan {
    /// Absolute path to the Xray executable.
    pub xray_bin: PathBuf,
    /// Configuration text from tp_xrayconf::generate_probe. tp-xrayconf generates the configuration and
    /// this crate runs it.
    pub config_json: String,
    /// Xray runs here so relative paths such as `XRAY_LOCATION_CERT=.` resolve as they do for a connection.
    pub working_dir: PathBuf,
    pub targets: Vec<ProbeTarget>,
}

/// Measures time to first byte through a node.
#[derive(Debug, Clone)]
pub struct Prober {
    host: String,
    port: u16,
    path: String,
    deadline: Duration,
}

impl Prober {
    /// Parse an HTTP probe URL. This build has no TLS dependency; reject HTTPS instead of sending
    /// plaintext.
    pub fn new(url: &str) -> Result<Self, ErrorBody> {
        let rest = url.strip_prefix("http://").ok_or_else(|| {
            bad_request("Probe URL must use http:// (this build has no TLS support)")
        })?;
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        if authority.is_empty() {
            return Err(bad_request("Probe URL has no host"));
        }
        // An IPv6 literal looks like [::1]:8080. Only a colon outside the brackets can separate the port.
        let (host, port) = if let Some(end) = authority.rfind(']') {
            let host = &authority[..=end];
            let port = match authority[end + 1..].strip_prefix(':') {
                Some(p) => p
                    .parse::<u16>()
                    .map_err(|_| bad_request("Probe URL has an invalid port number"))?,
                None => 80,
            };
            (host, port)
        } else if let Some((h, p)) = authority.rsplit_once(':') {
            (
                h,
                p.parse::<u16>()
                    .map_err(|_| bad_request("Probe URL has an invalid port number"))?,
            )
        } else {
            (authority, 80)
        };
        if host.is_empty() {
            return Err(bad_request("Probe URL has no host"));
        }
        // Pass domain names through SOCKS5 so the core resolves them along the measured path.
        Ok(Self {
            host: host.to_string(),
            port,
            path: path.to_string(),
            deadline: PROBE_DEADLINE,
        })
    }

    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    /// Report each measurement as it finishes. Setup errors apply to the entire batch.
    pub async fn run<F: std::future::Future<Output = ()>>(
        &self,
        plan: &ProbePlan,
        mut report: impl FnMut(ProbeResult) -> F,
    ) -> Result<(), ErrorBody> {
        if plan.targets.is_empty() {
            return Err(bad_request("No nodes to probe"));
        }
        tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&plan.working_dir)
            .await
            .map_err(|e| {
                ErrorBody::new(
                    ErrorCode::DatapathUnavailable,
                    format!(
                        "Cannot create probe working directory {}: {e}",
                        plan.working_dir.display()
                    ),
                )
            })?;
        let core = tp_datapath::start_probe(
            &plan.xray_bin,
            &plan.working_dir,
            &plan.config_json,
            plan.targets
                .iter()
                .map(|target| target.socks_addr)
                .collect(),
            READY_DEADLINE,
        )
        .await?;
        let mut tasks = tokio::task::JoinSet::new();
        for target in &plan.targets {
            let target = target.clone();
            let prober = self.clone();
            tasks.spawn(async move { prober.probe_one(&target).await });
        }
        while let Some(result) = tasks.join_next().await {
            report(result.expect("probe task panicked")).await;
        }

        core.kill().await;
        Ok(())
    }

    /// Return one result per node. Preserve failures instead of reporting zero milliseconds.
    pub async fn probe_one(&self, target: &ProbeTarget) -> ProbeResult {
        match self.measure(target.socks_addr).await {
            Ok(ttfb_ms) => ProbeResult::measured(target.node_id.clone(), ttfb_ms, now_ms()),
            Err(error) => ProbeResult::failed(target.node_id.clone(), error, now_ms()),
        }
    }

    /// Connect through socks_addr, issue a GET and measure milliseconds to the first response byte.
    pub async fn measure(&self, socks_addr: SocketAddr) -> Result<u32, ErrorBody> {
        let deadline = Instant::now() + self.deadline;
        let mut stream = socks5_connect(socks_addr, &self.host, self.port, deadline).await?;

        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: tp-probe/{}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            self.path,
            self.host,
            env!("CARGO_PKG_VERSION")
        );
        // Start timing when sending the request, including the local write in the elapsed time.
        let started = Instant::now();
        before(
            deadline,
            "send probe request",
            stream.write_all(request.as_bytes()),
        )
        .await?;

        let mut buf = [0u8; 64];
        let n = before(deadline, "await first byte", stream.read(&mut buf)).await?;
        if n == 0 {
            return Err(ErrorBody::new(
                ErrorCode::Io,
                "Peer closed the connection without returning a response byte",
            ));
        }
        Ok(started.elapsed().as_millis().min(u32::MAX as u128) as u32)
    }
}

/// Minimal unauthenticated SOCKS5 CONNECT client. The small protocol subset avoids an extra dependency and
/// potential version conflicts.
async fn socks5_connect(
    proxy: SocketAddr,
    host: &str,
    port: u16,
    deadline: Instant,
) -> Result<tokio::net::TcpStream, ErrorBody> {
    let mut stream =
        match tokio::time::timeout_at(deadline.into(), tokio::net::TcpStream::connect(proxy)).await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                return Err(ErrorBody::new(
                    ErrorCode::Io,
                    format!("Could not connect to local probe port {proxy}: {e}"),
                ))
            }
            Err(_) => {
                return Err(ErrorBody::new(
                    ErrorCode::Io,
                    format!("Connection to local probe port {proxy} timed out"),
                ))
            }
        };
    let _ = stream.set_nodelay(true);

    // 1) Offer only the no-authentication method.
    before(
        deadline,
        "SOCKS5 negotiation",
        stream.write_all(&[0x05, 0x01, 0x00]),
    )
    .await?;
    let mut greeting = [0u8; 2];
    before(
        deadline,
        "SOCKS5 negotiation response",
        stream.read_exact(&mut greeting),
    )
    .await?;
    if greeting[0] != 0x05 {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!("Peer is not a SOCKS5 server (version byte {})", greeting[0]),
        ));
    }
    if greeting[1] != 0x00 {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!(
                "Proxy requires authentication method {}; probe supports no authentication",
                greeting[1]
            ),
        ));
    }

    // 2) Send CONNECT.
    let mut req = vec![0x05, 0x01, 0x00];
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        req.push(0x01);
        req.extend_from_slice(&ip.octets());
    } else if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        req.push(0x04);
        req.extend_from_slice(&ip.octets());
    } else {
        // Let the core resolve names using its own DNS policy; early resolution would change the path.
        let trimmed = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host);
        if trimmed.len() > 255 {
            return Err(bad_request("Probe destination hostname is too long"));
        }
        req.push(0x03);
        req.push(trimmed.len() as u8);
        req.extend_from_slice(trimmed.as_bytes());
    }
    req.extend_from_slice(&port.to_be_bytes());
    before(deadline, "SOCKS5 CONNECT request", stream.write_all(&req)).await?;

    // 3) Read the reply and discard BND.ADDR and BND.PORT using the length for ATYP.
    let mut head = [0u8; 4];
    before(deadline, "SOCKS5 reply", stream.read_exact(&mut head)).await?;
    if head[1] != 0x00 {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!("SOCKS5 CONNECT refused (reply={})", head[1]),
        ));
    }
    let len = match head[3] {
        0x01 => 4,
        0x04 => 16,
        0x03 => before(deadline, "SOCKS5 reply", stream.read_u8()).await? as usize,
        other => {
            return Err(ErrorBody::new(
                ErrorCode::Io,
                format!("SOCKS5 returned unknown address type {other}"),
            ))
        }
    };
    let mut address = [0; 255 + 2];
    before(
        deadline,
        "SOCKS5 reply",
        stream.read_exact(&mut address[..len + 2]),
    )
    .await?;
    Ok(stream)
}

/// Use one deadline for all awaits. Renewing the budget at each stage would multiply the worst-case
/// duration.
async fn before<T>(
    deadline: Instant,
    what: &str,
    operation: impl std::future::Future<Output = std::io::Result<T>>,
) -> Result<T, ErrorBody> {
    match tokio::time::timeout_at(deadline.into(), operation).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(ErrorBody::new(ErrorCode::Io, format!("{what} failed: {e}"))),
        Err(_) => Err(ErrorBody::new(
            ErrorCode::Io,
            format!("{what} timed out (budget exhausted)"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe_plan(xray_bin: PathBuf) -> ProbePlan {
        ProbePlan {
            xray_bin,
            working_dir: std::env::temp_dir(),
            config_json: "{}".into(),
            targets: vec![ProbeTarget {
                node_id: NodeId::new("local"),
                socks_addr: "127.0.0.1:0".parse().unwrap(),
            }],
        }
    }

    #[tokio::test]
    async fn early_exit_reports_the_core_error_even_if_the_config_write_fails() {
        let mut plan = probe_plan("/usr/bin/false".into());
        plan.config_json = " ".repeat(1024 * 1024);
        let error = Prober::new("http://127.0.0.1/")
            .unwrap()
            .run(&plan, |_| async {
                panic!("no measurements before readiness")
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::CoreExitedEarly);
        assert_eq!(error.detail.as_ref().unwrap()["exit_code"], 1);
    }

    #[tokio::test]
    async fn local_setup_failures_report_datapath_unavailable() {
        let prober = Prober::new("http://127.0.0.1/").unwrap();
        let missing = probe_plan("/dev/null/missing-xray".into());
        let mut bad_dir = probe_plan("/usr/bin/false".into());
        bad_dir.working_dir = "/dev/null".into();
        for plan in [missing, bad_dir] {
            let error = prober.run(&plan, |_| async {}).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::DatapathUnavailable);
        }
    }

    #[test]
    fn parses_http_urls() {
        let p = Prober::new("http://cp.cloudflare.com/generate_204").unwrap();
        assert_eq!(p.host, "cp.cloudflare.com");
        assert_eq!(p.port, 80);
        assert_eq!(p.path, "/generate_204");

        let p = Prober::new("http://127.0.0.1:18080/").unwrap();
        assert_eq!(p.host, "127.0.0.1");
        assert_eq!(p.port, 18080);
        assert_eq!(p.path, "/");

        let p = Prober::new("http://[::1]:9090/x").unwrap();
        assert_eq!(p.host, "[::1]");
        assert_eq!(p.port, 9090);
        assert_eq!(p.path, "/x");

        // no path
        let p = Prober::new("http://example.com").unwrap();
        assert_eq!(p.path, "/");
        assert_eq!(p.port, 80);
    }

    /// Reject HTTPS explicitly. The build has no TLS dependency and must never downgrade the request.
    #[test]
    fn rejects_https_instead_of_downgrading() {
        let err = Prober::new("https://example.com/").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidRequest);
        assert!(err.message.contains("http://"));
    }

    /// Use a minimal local SOCKS5 server to verify the handshake and TTFB measurement independently of
    /// Xray.
    #[tokio::test]
    async fn measures_ttfb_through_a_socks5_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut greet = [0u8; 3];
            sock.read_exact(&mut greet).await.unwrap();
            sock.write_all(&[0x05, 0x00]).await.unwrap();
            let mut head = [0u8; 5];
            sock.read_exact(&mut head).await.unwrap();
            let alen = head[4] as usize;
            let mut rest = vec![0u8; alen + 2];
            sock.read_exact(&mut rest).await.unwrap();
            sock.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
            // Return a single byte after receiving the request.
            let mut buf = [0u8; 256];
            let _ = sock.read(&mut buf).await;
            sock.write_all(b"H").await.unwrap();
        });

        let prober = Prober::new("http://example.com/generate_204").unwrap();
        let ms = prober.measure(addr).await.unwrap();
        assert!(
            ms < 3000,
            "loopback TTFB unexpectedly reached one second: {ms}"
        );
    }

    /// When CONNECT is refused the failure should reflect the proxy response, rather than a timeout.
    #[tokio::test]
    async fn reports_socks_rejection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut greet = [0u8; 3];
            sock.read_exact(&mut greet).await.unwrap();
            sock.write_all(&[0x05, 0x00]).await.unwrap();
            let mut head = [0u8; 5];
            sock.read_exact(&mut head).await.unwrap();
            let alen = head[4] as usize;
            let mut rest = vec![0u8; alen + 2];
            sock.read_exact(&mut rest).await.unwrap();
            // reply = 0x02 (connection not allowed)
            sock.write_all(&[0x05, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
        });
        let prober = Prober::new("http://example.com/").unwrap();
        let err = prober.measure(addr).await.unwrap_err();
        assert!(err.message.contains("refused"), "actual: {}", err.message);
    }

    /// With no listener, report failure instead of zero latency.
    #[tokio::test]
    async fn measure_fails_when_nothing_listens() {
        let prober = Prober::new("http://example.com/")
            .unwrap()
            .with_deadline(Duration::from_millis(300));
        let err = prober
            .measure("127.0.0.1:1".parse().unwrap())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Io);
    }

    /// Exactly one ProbeResult field must be Some.
    #[tokio::test]
    async fn probe_one_produces_consistent_results() {
        let prober = Prober::new("http://example.com/")
            .unwrap()
            .with_deadline(Duration::from_millis(300));
        let target = ProbeTarget {
            node_id: NodeId::new("n1"),
            socks_addr: "127.0.0.1:1".parse().unwrap(),
        };
        let result = prober.probe_one(&target).await;
        assert!(
            result.is_consistent(),
            "expected exactly one of measured or failed"
        );
        assert!(result.ttfb_ms.is_none());
        assert!(result.error.is_some());
        assert_eq!(result.node_id, NodeId::new("n1"));
    }
}
