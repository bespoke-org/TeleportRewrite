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
//!
//! # Event-driven readiness
//!
//! Try the listener after each line of core output and once more when both streams close.
//! A core exit or startup timeout produces one failure per target.
//! Probe nodes sequentially so simultaneous tests do not compete for CPU and uplink bandwidth.

mod verify;
pub use verify::{verify_session, SessionPath};

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tp_contract::error::{bad_request, ErrorBody, ErrorCode};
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
        tokio::fs::create_dir_all(&plan.working_dir)
            .await
            .map_err(|e| {
                ErrorBody::new(
                    ErrorCode::Io,
                    format!(
                        "Cannot create probe working directory {}: {e}",
                        plan.working_dir.display()
                    ),
                )
            })?;
        let mut child = spawn_core(plan)?;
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

        let results = match wait_until_ready(&mut child, plan, &mut ticks, &recent, READY_DEADLINE)
            .await
        {
            Ok(()) => self.probe_targets(&plan.targets).await,
            Err(error) => plan
                .targets
                .iter()
                .map(|target| ProbeResult::failed(target.node_id.clone(), error.clone(), now_ms()))
                .collect(),
        };

        // Terminate the temporary instance with SIGKILL. It has no state to flush; sending SIGTERM would
        // require a libc dependency.
        let _ = child.start_kill();
        let _ = child.wait().await;
        for reader in readers {
            reader.abort();
        }
        Ok(results)
    }

    async fn probe_targets(&self, targets: &[ProbeTarget]) -> Vec<ProbeResult> {
        let mut results = Vec::with_capacity(targets.len());
        // Probe one target at a time so contention on the shared uplink doesn't skew latency measurements.
        for target in targets {
            results.push(self.probe_one(target).await);
        }
        results
    }

    /// Return one result per node. Preserve failures instead of reporting zero milliseconds.
    pub async fn probe_one(&self, target: &ProbeTarget) -> ProbeResult {
        match self.measure(target.socks_addr).await {
            Ok(ttfb_ms) => ProbeResult::measured(target.node_id.clone(), ttfb_ms, now_ms()),
            Err(error) => ProbeResult::failed(target.node_id.clone(), error, now_ms()),
        }
    }

    fn request(&self) -> String {
        let authority = if self.port == 80 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        };
        format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: tp-probe/{}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            self.path,
            authority,
            env!("CARGO_PKG_VERSION")
        )
    }

    /// Connect through socks_addr, issue a GET and measure milliseconds to the first response byte.
    pub async fn measure(&self, socks_addr: SocketAddr) -> Result<u32, ErrorBody> {
        let deadline = Instant::now() + self.deadline;
        let mut stream = socks5_connect(socks_addr, &self.host, self.port, deadline).await?;

        let request = self.request();
        // Start timing when sending the request, including the local write in the elapsed time.
        let started = Instant::now();
        write_before(
            deadline,
            &mut stream,
            request.as_bytes(),
            "send probe request",
        )
        .await?;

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
    write_before(
        deadline,
        &mut stream,
        &[0x05, 0x01, 0x00],
        "SOCKS5 negotiation",
    )
    .await?;
    let mut greeting = [0u8; 2];
    read_exact_before(
        deadline,
        &mut stream,
        &mut greeting,
        "SOCKS5 negotiation response",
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
        Err(_) => Err(ErrorBody::new(
            ErrorCode::Io,
            format!("{what} timed out (budget exhausted)"),
        )),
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
        Err(_) => Err(ErrorBody::new(
            ErrorCode::Io,
            format!("{what} timed out (budget exhausted)"),
        )),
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
        Err(_) => Err(ErrorBody::new(
            ErrorCode::Io,
            format!("{what} timed out (budget exhausted)"),
        )),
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

fn spawn_core(plan: &ProbePlan) -> Result<Child, ErrorBody> {
    Command::new(&plan.xray_bin)
        .args(["run", "-format", "json", "-c", "stdin:"])
        .current_dir(&plan.working_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Ensure the temporary instance cannot become an orphan.
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            ErrorBody::new(
                ErrorCode::DatapathUnavailable,
                format!("Cannot execute {}: {e}", plan.xray_bin.display()),
            )
        })
}

/// Send the probe config to Xray on stdin and close the pipe. The batch is ready to start
/// probing once a TCP connection to the first target's local SOCKS port succeeds.
///
/// Check the port after sending the config, on each output line, and once when both streams close.
/// A single deadline covers startup and diagnostic collection.
async fn wait_until_ready(
    child: &mut Child,
    plan: &ProbePlan,
    ticks: &mut mpsc::UnboundedReceiver<()>,
    recent: &Arc<Mutex<Vec<String>>>,
    timeout: Duration,
) -> Result<(), ErrorBody> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ErrorBody::new(ErrorCode::Internal, "Missing probe core stdin"))?;
    let listening = async {
        let write = stdin.write_all(plan.config_json.as_bytes()).await;
        drop(stdin); // Xray reads the JSON through EOF before opening its listeners.
        if let Err(error) = write {
            if error.kind() == std::io::ErrorKind::BrokenPipe {
                return None;
            }
            return Some(Err(ErrorBody::new(
                ErrorCode::Io,
                format!("Failed to send probe configuration: {error}"),
            )));
        }
        let addr = plan.targets[0].socks_addr;
        if socks_is_connectable(addr).await || listener_ready_on_output(addr, ticks).await {
            return Some(Ok(()));
        }
        None
    };

    tokio::select! {
        biased;
        status = child.wait() => {
            let status = status.map_err(|e| ErrorBody::new(ErrorCode::Io, format!("Could not wait for probe core: {e}")))?;
            let output = drain_recent(ticks, recent, deadline).await;
            Err(early_exit_error(status.code(), &output))
        }
        // A broken stdin pipe or output EOF before readiness yields None. Keep waiting for exit or timeout.
        Some(result) = listening => result,
        _ = tokio::time::sleep_until(deadline) => {
            Err(ErrorBody::new(
                ErrorCode::DatapathUnavailable,
                format!("Temporary probe core did not become ready within {timeout:?}"),
            ).with_detail(serde_json::json!({ "recent_output": recent_snapshot(recent) })))
        }
    }
}

/// After the initial connection fails, each output line and the final EOF trigger a fresh attempt.
async fn listener_ready_on_output(
    addr: SocketAddr,
    ticks: &mut mpsc::UnboundedReceiver<()>,
) -> bool {
    loop {
        let event = ticks.recv().await;
        if socks_is_connectable(addr).await {
            return true;
        }
        if event.is_none() {
            return false;
        }
    }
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

/// After exit, spend at most 500 ms of the remaining startup budget draining the readers.
///
/// Process death can precede delivery of the final log line. Draining preserves useful recent_output in the
/// failure details.
async fn drain_recent(
    ticks: &mut mpsc::UnboundedReceiver<()>,
    recent: &Arc<Mutex<Vec<String>>>,
    startup_deadline: tokio::time::Instant,
) -> Vec<String> {
    let deadline = startup_deadline.min(tokio::time::Instant::now() + Duration::from_millis(500));
    let _ =
        tokio::time::timeout_at(deadline, async { while ticks.recv().await.is_some() {} }).await;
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

fn early_exit_error(code: Option<i32>, recent: &[String]) -> ErrorBody {
    let code_text = code
        .map(|c| c.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let message = format!("Temporary probe core exited before readiness (exit code {code_text})");
    ErrorBody::new(ErrorCode::CoreExitedEarly, message).with_detail(serde_json::json!({
        "exit_code": code,
        "recent_output": recent,
    }))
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

    /// Every target gets the core's exit status in request order, even if the config write fails.
    #[tokio::test]
    async fn early_exit_reaches_every_target() {
        let mut plan = probe_plan("/usr/bin/false".into());
        plan.targets.push(ProbeTarget {
            node_id: NodeId::new("second"),
            socks_addr: "127.0.0.1:0".parse().unwrap(),
        });
        // Exceed the pipe buffer so the early exit also interrupts the config write.
        plan.config_json = " ".repeat(1024 * 1024);
        let results = Prober::new("http://127.0.0.1/")
            .unwrap()
            .run(&plan)
            .await
            .expect("launch the probe core");
        assert_eq!(results.len(), plan.targets.len());
        for (result, target) in results.iter().zip(&plan.targets) {
            assert_eq!(result.node_id, target.node_id);
            let error = result.error.as_ref().expect("false exits before readiness");
            assert_eq!(error.code, ErrorCode::CoreExitedEarly);
            assert_eq!(error.detail.as_ref().unwrap()["exit_code"], 1);
        }
    }

    /// A missing executable fails at spawn, before any probe results are produced.
    #[tokio::test]
    async fn missing_probe_core_reports_datapath_unavailable() {
        let plan = probe_plan("/dev/null/missing-xray".into());
        let error = Prober::new("http://127.0.0.1/")
            .unwrap()
            .run(&plan)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::DatapathUnavailable);
    }

    /// A process that stays alive without opening its listener should report a readiness timeout.
    #[tokio::test]
    async fn live_probe_core_times_out_as_unavailable() {
        let plan = probe_plan("/bin/sleep".into());
        let mut child = Command::new(&plan.xray_bin)
            .arg("60")
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (_sender, mut ticks) = mpsc::unbounded_channel();
        let recent = Arc::new(Mutex::new(Vec::new()));
        let error = wait_until_ready(
            &mut child,
            &plan,
            &mut ticks,
            &recent,
            Duration::from_millis(20),
        )
        .await
        .unwrap_err();
        assert!(child.try_wait().unwrap().is_none());
        child.kill().await.unwrap();
        assert_eq!(error.code, ErrorCode::DatapathUnavailable);
    }

    /// Xray can open the port after the first check and then close both streams without a log line.
    #[tokio::test]
    async fn output_eof_checks_the_listener_one_last_time() {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = socket.local_addr().unwrap();
        assert!(!socks_is_connectable(addr).await);
        let _listener = socket.listen(1).unwrap();
        let (sender, mut ticks) = mpsc::unbounded_channel();
        drop(sender);
        assert!(listener_ready_on_output(addr, &mut ticks).await);
    }

    /// A descendant can hold an output pipe open after Xray exits. The drain deadline must
    /// preserve the status we already collected.
    #[tokio::test]
    async fn diagnostic_drain_preserves_exit_status_at_the_deadline() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 23"])
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // Keep the stdin handle for the startup routine while reaping the fixture deterministically.
        let stdin = child.stdin.take();
        assert_eq!(child.wait().await.unwrap().code(), Some(23));
        child.stdin = stdin;

        let (_open_pipe, mut ticks) = mpsc::unbounded_channel();
        let recent = Arc::new(Mutex::new(vec!["malformed config".to_owned()]));
        let plan = probe_plan("/bin/sh".into());
        let error = wait_until_ready(
            &mut child,
            &plan,
            &mut ticks,
            &recent,
            Duration::from_millis(20),
        )
        .await
        .unwrap_err();
        let detail = error.detail.expect("exit details");
        assert_eq!(detail["exit_code"], 23);
        assert_eq!(detail["recent_output"][0], "malformed config");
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
        assert!(p.request().contains("\r\nHost: 127.0.0.1:18080\r\n"));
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

    async fn accept_request(listener: &tokio::net::TcpListener) -> (tokio::net::TcpStream, String) {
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
        let mut lines = BufReader::new(&mut sock).lines();
        while !lines.next_line().await.unwrap().unwrap().is_empty() {}
        (sock, String::from_utf8(rest[..alen].to_vec()).unwrap())
    }

    #[tokio::test]
    async fn verification_retries_another_service_through_the_same_proxy() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut first, host) = accept_request(&listener).await;
            first
                .write_all(b"HTTP/1.1 503 Unavailable\r\n\r\n")
                .await
                .unwrap();
            let (mut second, fallback) = accept_request(&listener).await;
            assert_ne!(host, fallback);
            second
                .write_all(b"HTTP/1.1 204 No Content\r\n")
                .await
                .unwrap();
            second.write_all(b"\r\n").await.unwrap();
        });
        verify_session(SessionPath::Socks(addr), DEFAULT_PROBE_URL)
            .await
            .unwrap();
        server.await.unwrap();
    }

    /// Use a minimal local SOCKS5 server to verify the handshake and TTFB measurement independently of
    /// Xray.
    #[tokio::test]
    async fn measures_ttfb_through_a_socks5_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = accept_request(&listener).await;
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
