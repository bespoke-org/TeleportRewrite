//! xt-probe measures time to first byte (TTFB).
//!
//! # Why measure an HTTP response?
//!
//! ICMP latency says little about fetching a page through a proxy. A first-byte measurement reflects
//! request delivery, proxy forwarding and the destination response. Connection and encryption setup also
//! matter for the overall probe.
//!
//! # Routing probes through a specific node
//!
//! A SOCKS inbound cannot choose an outbound per request. `xt_xrayconf::generate_probe` builds a separate
//! temporary core configuration with one local SOCKS port and routing rule per node. Launch that core and
//! send an HTTP GET through the corresponding port.
//!
//! The probe leaves the user's active instance and configuration alone.
//!
//! # Event-driven readiness
//!
//! As in xt-datapath, try the listener after each line of core output. If the process exits or both output
//! streams close, fail every remaining node with the observed cause. The deadline bounds total waiting.
//! Probe nodes sequentially so simultaneous tests do not compete for CPU and uplink bandwidth.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use xt_contract::error::{bad_request, ErrorBody, ErrorCode};
use xt_contract::model::{NodeId, ProbeResult};

/// Default target: Cloudflare's generate_204 endpoint, which returns an empty body.
///
/// The daemon can substitute a loopback origin for tests and offline use. Requests still traverse the node
/// being tested.
pub const DEFAULT_PROBE_URL: &str = "http://cp.cloudflare.com/generate_204";

/// Deadline for one node, including connection, handshake, request and first byte.
pub const PROBE_DEADLINE: Duration = Duration::from_secs(5);

/// Deadline for temporary core readiness.
const READY_DEADLINE: Duration = Duration::from_secs(10);

/// Number of recent output lines to retain in failure detail.
const RECENT_LINES: usize = 20;

/// One node ID and its dedicated local SOCKS port.
#[derive(Debug, Clone)]
pub struct ProbeTarget {
    pub node_id: NodeId,
    pub socks_addr: SocketAddr,
}

/// Inputs for a batch of probes.
#[derive(Debug, Clone)]
pub struct ProbePlan {
    pub xray_bin: PathBuf,
    /// Configuration text from xt_xrayconf::generate_probe. xt-xrayconf generates the configuration and
    /// this crate runs it.
    pub config_json: String,
    /// Save to a real path so diagnostics can inspect the configuration the core read.
    pub config_path: PathBuf,
    pub targets: Vec<ProbeTarget>,
}

/// Measures time to first byte through a node.
#[derive(Debug)]
pub struct Prober {
    host: String,
    port: u16,
    path: String,
    /// Original URL for error messages.
    url: String,
    deadline: Duration,
}

impl Prober {
    /// Parse an HTTP probe URL. This build has no TLS dependency; reject HTTPS instead of sending
    /// plaintext.
    pub fn new(url: &str) -> Result<Self, ErrorBody> {
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| bad_request("Probe URL must use http:// (this build has no TLS support)"))?;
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
            url: url.to_string(),
            deadline: PROBE_DEADLINE,
        })
    }

    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }

    pub fn target_url(&self) -> &str {
        &self.url
    }

    /// Launch a temporary core and probe each node. Return one measured or failed result with its timestamp
    /// per target, in plan.targets order.
    pub async fn run(&self, plan: &ProbePlan) -> Result<Vec<ProbeResult>, ErrorBody> {
        if plan.targets.is_empty() {
            return Err(bad_request("No nodes to probe"));
        }
        if !plan.xray_bin.is_file() {
            return Err(ErrorBody::new(
                ErrorCode::DatapathUnavailable,
                format!("Xray executable is missing or is not a file: {}", plan.xray_bin.display()),
            ));
        }
        if let Some(dir) = plan.config_path.parent() {
            if !dir.as_os_str().is_empty() {
                tokio::fs::create_dir_all(dir).await.map_err(|e| {
                    ErrorBody::new(ErrorCode::Io, format!("Failed to create probe configuration directory: {e}"))
                })?;
            }
        }
        tokio::fs::write(&plan.config_path, plan.config_json.as_bytes())
            .await
            .map_err(|e| ErrorBody::new(ErrorCode::Io, format!("Failed to write probe configuration: {e}")))?;

        let mut child = spawn_core(&plan.xray_bin, &plan.config_path)?;
        // One task per output stream turns lines into events. The channel closes when both tasks finish.
        let (tick_tx, mut ticks) = mpsc::unbounded_channel::<()>();
        // Retain recent output so a startup failure includes the core's explanation.
        let recent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let mut readers = Vec::new();
        if let Some(out) = child.stdout.take() {
            readers.push(spawn_line_reader(out, tick_tx.clone(), recent.clone()));
        }
        if let Some(err) = child.stderr.take() {
            readers.push(spawn_line_reader(err, tick_tx.clone(), recent.clone()));
        }
        drop(tick_tx);

        // Wait for the first node's SOCKS listener using output events.
        let first = plan.targets[0].socks_addr;
        let readiness = if socks_is_connectable(first).await {
            Ok(())
        } else {
            let deadline_at = tokio::time::Instant::now() + READY_DEADLINE;
            loop {
                tokio::select! {
                    biased;
                    status = child.wait() => {
                        break Err(core_error(
                            "Temporary probe core exited before readiness",
                            status.ok().and_then(|s| s.code()),
                            // Process exit and output delivery are independent. Drain remaining lines to
                            // capture failure diagnostics.
                            &drain_recent(&mut ticks, &recent).await,
                        ));
                    }
                    event = ticks.recv() => {
                        if socks_is_connectable(first).await {
                            break Ok(());
                        }
                        if event.is_none() {
                            let code = child.wait().await.ok().and_then(|s| s.code());
                            break Err(core_error("Temporary probe core exited (output streams closed)", code, &recent_snapshot(&recent)));
                        }
                    }
                    _ = tokio::time::sleep_until(deadline_at) => {
                        break Err(core_error("Temporary probe core did not become ready before the deadline", None, &recent_snapshot(&recent)));
                    }
                }
            }
        };

        // Recent output may be empty if the reader has not run. Readiness depends on the listener itself.
        if let Err(error) = readiness {
            // Stop the temporary instance so repeated probes cannot leave processes behind.
            let _ = child.start_kill();
            let _ = child.wait().await;
            for reader in readers {
                reader.abort();
            }
            return Ok(plan
                .targets
                .iter()
                .map(|t| ProbeResult::failed(t.node_id.clone(), error.clone(), now_ms()))
                .collect());
        }

        // Probe nodes sequentially to avoid resource contention.
        let mut results = Vec::with_capacity(plan.targets.len());
        for target in &plan.targets {
            let result = self.probe_one(target).await;
            results.push(result);
        }

        // Terminate the temporary instance with SIGKILL. It has no state to flush; sending SIGTERM would
        // require a libc dependency.
        let _ = child.start_kill();
        let _ = child.wait().await;
        for reader in readers {
            reader.abort();
        }
        let _ = tokio::fs::remove_file(&plan.config_path).await;
        Ok(results)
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
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: xraytun-probe/{}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            self.path,
            self.host,
            env!("CARGO_PKG_VERSION")
        );
        // Start timing when sending the request, including the local write in the elapsed time.
        let started = Instant::now();
        write_before(deadline, &mut stream, request.as_bytes(), "send probe request").await?;

        let mut buf = [0u8; 64];
        let n = read_before(deadline, &mut stream, &mut buf, "await first byte").await?;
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
    let mut stream = match tokio::time::timeout_at(deadline.into(), tokio::net::TcpStream::connect(proxy)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            return Err(ErrorBody::new(ErrorCode::Io, format!("Could not connect to local probe port {proxy}: {e}")))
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
    write_before(deadline, &mut stream, &[0x05, 0x01, 0x00], "SOCKS5 negotiation").await?;
    let mut greeting = [0u8; 2];
    read_exact_before(deadline, &mut stream, &mut greeting, "SOCKS5 negotiation response").await?;
    if greeting[0] != 0x05 {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!("Peer is not a SOCKS5 server (version byte {})", greeting[0]),
        ));
    }
    if greeting[1] != 0x00 {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!("Proxy requires authentication method {}; probe supports no authentication", greeting[1]),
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
        let trimmed = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        if trimmed.len() > 255 {
            return Err(bad_request("Probe destination hostname is too long"));
        }
        req.push(0x03);
        req.push(trimmed.len() as u8);
        req.extend_from_slice(trimmed.as_bytes());
    }
    req.extend_from_slice(&port.to_be_bytes());
    write_before(deadline, &mut stream, &req, "SOCKS5 CONNECT request").await?;

    // 3) Read the reply and discard BND.ADDR and BND.PORT using the length for ATYP.
    let mut head = [0u8; 4];
    read_exact_before(deadline, &mut stream, &mut head, "SOCKS5 reply").await?;
    if head[1] != 0x00 {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!("SOCKS5 CONNECT refused (reply={})", head[1]),
        ));
    }
    match head[3] {
        0x01 => skip_before(deadline, &mut stream, 4 + 2, "SOCKS5 reply").await?,
        0x04 => skip_before(deadline, &mut stream, 16 + 2, "SOCKS5 reply").await?,
        0x03 => {
            let mut len = [0u8; 1];
            read_exact_before(deadline, &mut stream, &mut len, "SOCKS5 reply").await?;
            skip_before(deadline, &mut stream, len[0] as usize + 2, "SOCKS5 reply").await?;
        }
        other => {
            return Err(ErrorBody::new(
                ErrorCode::Io,
                format!("SOCKS5 returned unknown address type {other}"),
            ))
        }
    }
    Ok(stream)
}

/// Use one deadline for all awaits. Renewing the budget at each stage would multiply the worst-case
/// duration.
async fn write_before(
    deadline: Instant,
    stream: &mut tokio::net::TcpStream,
    bytes: &[u8],
    what: &'static str,
) -> Result<(), ErrorBody> {
    match tokio::time::timeout_at(deadline.into(), stream.write_all(bytes)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(ErrorBody::new(ErrorCode::Io, format!("{what} failed: {e}"))),
        Err(_) => Err(ErrorBody::new(ErrorCode::Io, format!("{what} timed out (budget exhausted)"))),
    }
}

async fn read_before(
    deadline: Instant,
    stream: &mut tokio::net::TcpStream,
    buf: &mut [u8],
    what: &'static str,
) -> Result<usize, ErrorBody> {
    match tokio::time::timeout_at(deadline.into(), stream.read(buf)).await {
        Ok(Ok(n)) => Ok(n),
        Ok(Err(e)) => Err(ErrorBody::new(ErrorCode::Io, format!("{what} failed: {e}"))),
        Err(_) => Err(ErrorBody::new(ErrorCode::Io, format!("{what} timed out (budget exhausted)"))),
    }
}

async fn read_exact_before(
    deadline: Instant,
    stream: &mut tokio::net::TcpStream,
    buf: &mut [u8],
    what: &'static str,
) -> Result<(), ErrorBody> {
    match tokio::time::timeout_at(deadline.into(), stream.read_exact(buf)).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(ErrorBody::new(ErrorCode::Io, format!("{what} failed: {e}"))),
        Err(_) => Err(ErrorBody::new(ErrorCode::Io, format!("{what} timed out (budget exhausted)"))),
    }
}

async fn skip_before(
    deadline: Instant,
    stream: &mut tokio::net::TcpStream,
    len: usize,
    what: &'static str,
) -> Result<(), ErrorBody> {
    let mut buf = vec![0u8; len];
    read_exact_before(deadline, stream, &mut buf, what).await
}

fn spawn_core(xray_bin: &Path, config_path: &Path) -> Result<Child, ErrorBody> {
    let mut cmd = Command::new(xray_bin);
    cmd.arg("run")
        .arg("-c")
        .arg(config_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Ensure the temporary instance cannot become an orphan.
        .kill_on_drop(true);
    if let Some(dir) = config_path.parent() {
        if !dir.as_os_str().is_empty() {
            cmd.current_dir(dir);
        }
    }
    cmd.spawn().map_err(|e| {
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("Cannot execute {}: {e}", xray_bin.display()),
        )
    })
}

/// Emit an event for each line and retain recent output for failure details.
fn spawn_line_reader<R>(
    reader: R,
    ticks: mpsc::UnboundedSender<()>,
    recent: Arc<Mutex<Vec<String>>>,
) -> tokio::task::JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(mut recent) = recent.lock() {
                if recent.len() == RECENT_LINES {
                    recent.remove(0);
                }
                recent.push(line);
            }
            if ticks.send(()).is_err() {
                break;
            }
        }
    })
}

fn recent_snapshot(recent: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    match recent.lock() {
        Ok(lines) => lines.clone(),
        // A poisoned lock indicates a reader panic. Return no recent lines instead of triggering another
        // panic (release builds abort).
        Err(_) => Vec::new(),
    }
}

/// After exit, allow up to 500 ms for readers to drain before taking the snapshot.
///
/// Process death can precede delivery of the final log line. Draining preserves useful recent_output in the
/// failure details.
async fn drain_recent(
    ticks: &mut mpsc::UnboundedReceiver<()>,
    recent: &Arc<Mutex<Vec<String>>>,
) -> Vec<String> {
    let _ = tokio::time::timeout(Duration::from_millis(500), async {
        while ticks.recv().await.is_some() {}
    })
    .await;
    recent_snapshot(recent)
}

async fn socks_is_connectable(addr: SocketAddr) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_millis(250),
            tokio::net::TcpStream::connect(addr)
        )
        .await,
        Ok(Ok(_))
    )
}

fn core_error(what: &str, code: Option<i32>, recent: &[String]) -> ErrorBody {
    let code_text = code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".to_string());
    ErrorBody::new(ErrorCode::CoreExitedEarly, format!("{what} (exit code {code_text})")).with_detail(
        serde_json::json!({
            "exit_code": code,
            "recent_output": recent,
        }),
    )
}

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
            sock.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await.unwrap();
            // Return a single byte after receiving the request.
            let mut buf = [0u8; 256];
            let _ = sock.read(&mut buf).await;
            sock.write_all(b"H").await.unwrap();
        });

        let prober = Prober::new("http://example.com/generate_204").unwrap();
        let ms = prober.measure(addr).await.unwrap();
        assert!(ms < 3000, "loopback TTFB unexpectedly reached one second: {ms}");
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
            sock.write_all(&[0x05, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await.unwrap();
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
        let err = prober.measure("127.0.0.1:1".parse().unwrap()).await.unwrap_err();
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
        assert!(result.is_consistent(), "expected exactly one of measured or failed");
        assert!(result.ttfb_ms.is_none());
        assert!(result.error.is_some());
        assert_eq!(result.node_id, NodeId::new("n1"));
    }
}
