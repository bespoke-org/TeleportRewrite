//! Xray subprocess startup, listener readiness and shutdown.
//!
//! Probe the required listeners during startup, racing the probes against process exit and
//! a single deadline. Xray can open a listener without writing another log line.
//!
//! # Shutdown
//!
//! Send SIGTERM first so Xray can close its listeners and connections. The kernel can stall when
//! closing a long-lived connection. If Xray is still running at the deadline, escalate to SIGKILL
//! and bound the wait for exit confirmation so the daemon can still restore networking.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::now_ms;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::broadcast;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tp_contract::error::{xray_unavailable, ErrorBody, ErrorCode};
use tp_contract::model::{LogLevel, LogLine};

/// Default deadline for readiness. A live listener timeout is DatapathUnavailable, distinct from
/// CoreExitedEarly.
const READY_DEADLINE: Duration = Duration::from_secs(15);

/// Maximum wait after SIGTERM before escalating to SIGKILL.
const STOP_DEADLINE: Duration = Duration::from_secs(5);

/// Keep the previous eight-second shutdown budget, including the SIGTERM grace period.
const REAP_DEADLINE: Duration = Duration::from_secs(3);

/// Bound xray version in case the binary ignores the subcommand and stays running.
const VERSION_DEADLINE: Duration = Duration::from_secs(10);

/// Bound the xray run -test preflight, which must also terminate.
const CONFIG_TEST_DEADLINE: Duration = Duration::from_secs(20);

const REPLACE_DEADLINE: Duration = Duration::from_secs(5);

/// Number of recent lines retained for CoreExitedEarly diagnostics.
const RECENT_LINES: usize = 20;

/// Defensive timeout for a single local connection attempt.
const CONNECT_ATTEMPT_DEADLINE: Duration = Duration::from_millis(250);

const READY_RETRY: Duration = Duration::from_millis(25);

const LOG_CHANNEL_CAPACITY: usize = 512;

/// Inputs needed to launch a datapath instance.
#[derive(Debug, Clone)]
pub struct DatapathSpec<'fd> {
    /// Absolute path to the Xray executable.
    pub xray_bin: PathBuf,
    pub config_path: PathBuf,
    /// Private Xray API listener. The caller owns its directory and cleanup.
    pub api_socket: Option<&'fd Path>,
    /// All TCP listeners must accept connections before the session is ready.
    pub required_addrs: Vec<SocketAddr>,
    /// The chosen verbosity controls forwarding core output to tracing. tp-xrayconf writes Xray's
    /// own loglevel to its configuration.
    pub log_level: LogLevel,
    /// Optional utun descriptor passed to Xray via XRAY_TUN_FD. In TUN mode the helper owns network
    /// configuration. Proxy mode uses None.
    pub tun_fd: Option<BorrowedFd<'fd>>,
}

/// A session has a version, a readiness timestamp and a public log stream.
pub struct RunningDatapath {
    process: XrayProcess,
    version: String,
    ready_at_ms: Option<u64>,
    log_tx: broadcast::Sender<LogLine>,
}

/// Own the child and both readers together, including when a probe is cancelled.
pub(super) struct XrayProcess {
    child: Child,
    _proxy_guard: Option<Child>,
    pid: u32,
    listeners: Vec<Listener>,
    recent: Arc<Mutex<VecDeque<String>>>,
    readers: JoinSet<()>,
}

/// Return immediately after spawn. Call [`RunningDatapath::wait_ready`] to confirm readiness.
pub async fn start(spec: &DatapathSpec<'_>) -> Result<RunningDatapath, ErrorBody> {
    if !spec.config_path.is_file() {
        return Err(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!(
                "Configuration file does not exist: {}",
                spec.config_path.display()
            ),
        ));
    }

    let version = read_version(&spec.xray_bin).await?;

    let mut listeners: Vec<_> = spec
        .required_addrs
        .iter()
        .copied()
        .map(Listener::Tcp)
        .collect();
    if let Some(path) = spec.api_socket {
        listeners.push(Listener::Api(path.to_owned()));
    }

    let mut cmd = core_command(&spec.xray_bin);
    cmd.arg("run").arg("-c").arg(&spec.config_path);
    cmd.stdin(Stdio::null());
    // Use the configuration directory as Xray's working directory so it can find relative assets
    // such as geoip.dat and geosite.dat.
    if let Some(dir) = spec.config_path.parent() {
        if !dir.as_os_str().is_empty() {
            cmd.current_dir(dir);
        }
    }

    let (log_tx, _) = broadcast::channel(LOG_CHANNEL_CAPACITY);
    let logs = (log_tx.clone(), spec.log_level);
    let process = launch(cmd, listeners, spec.tun_fd, Some(logs))?;
    Ok(RunningDatapath {
        process,
        version,
        ready_at_ms: None,
        log_tx,
    })
}

/// Launch a separate probe process. Keep its configuration off disk and its output
/// out of the session logs and tracing.
pub(super) async fn start_probe(
    binary: &Path,
    dir: &Path,
    config: &str,
    listeners: Vec<SocketAddr>,
    timeout: Duration,
) -> Result<XrayProcess, ErrorBody> {
    let mut cmd = Command::new(binary);
    cmd.args(["run", "-format", "json", "-c", "stdin:"])
        .current_dir(dir)
        .stdin(Stdio::piped());
    let listeners = listeners.into_iter().map(Listener::Tcp).collect();
    let mut process = launch(cmd, listeners, None, None)?;
    if let Err(mut error) = process.wait_for_startup(Some(config), timeout).await {
        process.kill().await;
        // A local child wait failure must not replace cached measurements for the batch.
        if error.code == ErrorCode::Io {
            error.code = ErrorCode::DatapathUnavailable;
        }
        return Err(error);
    }
    Ok(process)
}

type SessionLogs = (broadcast::Sender<LogLine>, LogLevel);

fn launch(
    mut cmd: Command,
    listeners: Vec<Listener>,
    tun_fd: Option<BorrowedFd<'_>>,
    logs: Option<SessionLogs>,
) -> Result<XrayProcess, ErrorBody> {
    if listeners.is_empty() {
        return Err(tp_contract::error::bad_request("Missing Xray listeners"));
    }
    // A pre-existing listener would satisfy the first probe before Xray can report a bind error.
    for listener in &listeners {
        listener.check_available()?;
    }

    let proxy_guard = if let Some(tunnel) = tun_fd {
        let fd = tunnel.as_raw_fd();
        cmd.env("XRAY_TUN_FD", fd.to_string());
        // Keep CLOEXEC in the daemon. A concurrent probe or fetch must never inherit this fd.
        // SAFETY: The borrow keeps fd valid through spawn. The child only calls fcntl and
        // reads errno between fork and exec. Neither operation allocates or takes a lock.
        unsafe {
            cmd.pre_exec(move || clear_cloexec(fd));
        }
        None
    } else {
        // kill_on_drop cannot run if the daemon crashes. Start the group leader first so
        // even a crash during startup closes its stdin and kills only this proxy or probe.
        let guard = Command::new("/bin/sh")
            .env_clear()
            .args(["-c", "read -r line; kill -KILL -$$"])
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .map_err(|e| {
                ErrorBody::new(
                    ErrorCode::DatapathUnavailable,
                    format!("Could not start /bin/sh for Xray cleanup: {e}"),
                )
            })?;
        cmd.process_group(guard.id().expect("new child has a PID") as i32);
        Some(guard)
    };

    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| {
            ErrorBody::new(
                ErrorCode::DatapathUnavailable,
                format!(
                    "Could not execute {}: {e}",
                    cmd.as_std().get_program().to_string_lossy()
                ),
            )
        })?;
    let pid = child.id().ok_or_else(|| {
        ErrorBody::new(
            ErrorCode::Internal,
            "Process spawned but its PID is unavailable",
        )
    })?;
    let recent = Arc::new(Mutex::new(VecDeque::with_capacity(RECENT_LINES)));
    let mut readers = JoinSet::new();
    if let Some(out) = child.stdout.take() {
        readers.spawn(read_output(out, "stdout", logs.clone(), recent.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.spawn(read_output(err, "stderr", logs, recent.clone()));
    }

    Ok(XrayProcess {
        child,
        _proxy_guard: proxy_guard,
        pid,
        listeners,
        recent,
        readers,
    })
}

/// Run `xray run -test -c <config>` to have Xray validate its configuration.
/// Preflight before launching the regular process so an invalid configuration can be reported as
/// [`ErrorCode::ConfigInvalid`] with the core's explanation.
pub async fn validate_config(xray_bin: &Path, config_path: &Path) -> Result<(), ErrorBody> {
    let output = tokio::time::timeout(
        CONFIG_TEST_DEADLINE,
        core_command(xray_bin)
            .arg("run")
            .arg("-test")
            .arg("-c")
            .arg(config_path)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| {
        // A hung preflight cannot establish configuration validity. Report a process timeout rather
        // than ConfigInvalid.
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!(
                "{} run -test did not return within {CONFIG_TEST_DEADLINE:?}",
                xray_bin.display()
            ),
        )
    })?
    .map_err(|e| execution_error(xray_bin, e))?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if geo_failure(&stderr) || geo_failure(&stdout) {
        return Err(geo_error());
    }
    let reason = if !stderr.is_empty() { stderr } else { stdout };
    Err(ErrorBody::new(
        ErrorCode::ConfigInvalid,
        format!("Xray rejected the configuration: {reason}"),
    )
    .with_detail(serde_json::json!({
        "exit_code": output.status.code(),
        "stderr": String::from_utf8_lossy(&output.stderr).trim(),
        "config_path": config_path.display().to_string(),
    })))
}

fn geo_failure(line: &str) -> bool {
    line.contains("geosite.dat") || line.contains("geoip.dat")
}

fn geo_error() -> ErrorBody {
    ErrorBody::new(ErrorCode::ConfigInvalid,
        "Xray could not load routing data. Restore geosite.dat and geoip.dat or remove the affected routing rules.")
}

pub(crate) fn asset_dir(binary: &Path) -> Option<PathBuf> {
    let dir = binary.parent()?;
    if dir.ends_with("Contents/MacOS") {
        return Some(dir.parent()?.join("Resources"));
    }
    // The session core runs in the configuration directory, unlike preflight.
    let path = std::env::var_os("XRAY_LOCATION_ASSET")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.to_owned());
    std::path::absolute(path).ok()
}

fn core_command(binary: &Path) -> Command {
    let mut cmd = Command::new(binary);
    if let Some(dir) = asset_dir(binary) {
        cmd.env("XRAY_LOCATION_ASSET", dir);
    }
    cmd
}

/// Replace the running core's rules. The JSON can contain private provider data,
/// so it must not appear in argv, child output forwarded to logs, or diagnostics.
pub async fn replace_rules(binary: &Path, socket: &Path, config: &str) -> Result<(), ErrorBody> {
    if !socket.is_absolute() {
        return Err(tp_contract::error::bad_request(
            "Expected an absolute Xray API socket path",
        ));
    }
    let mut server = OsString::from("--server=unix://");
    server.push(socket);
    let update = async {
        let mut child = core_command(binary)
            .args(["api", "adrules"])
            .arg(server)
            .arg("stdin:")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().expect("piped Xray stdin");
        stdin.write_all(config.as_bytes()).await?;
        drop(stdin);
        child.wait().await
    };
    match tokio::time::timeout(REPLACE_DEADLINE, update).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(_) => Err(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            "Could not replace Xray routing rules",
        )),
        Err(_) => Err(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            "Timed out replacing Xray routing rules",
        )),
    }
}

impl RunningDatapath {
    pub fn pid(&self) -> u32 {
        self.process.pid
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Subscribe to core logs. Slow consumers do not block readiness checks.
    pub fn logs(&self) -> broadcast::Receiver<LogLine> {
        self.log_tx.subscribe()
    }

    /// Return the first readiness time in epoch milliseconds once all listeners accept.
    pub async fn wait_ready(&mut self) -> Result<u64, ErrorBody> {
        self.wait_ready_within(READY_DEADLINE).await
    }

    /// Like [`Self::wait_ready`], with a caller-supplied deadline.
    async fn wait_ready_within(&mut self, deadline: Duration) -> Result<u64, ErrorBody> {
        if let Some(at) = self.ready_at_ms {
            self.process.ensure_running(None).await?;
            return Ok(at);
        }
        self.process.wait_for_startup(None, deadline).await?;
        let at = now_ms();
        self.ready_at_ms = Some(at);
        Ok(at)
    }

    /// Interrupt route commit or stats warmup if the core exits.
    pub async fn during_startup<T>(
        &mut self,
        operation: impl std::future::Future<Output = T>,
    ) -> Result<T, ErrorBody> {
        self.process.while_running(operation, None).await
    }

    pub async fn wait_exit(&mut self) -> Result<Option<i32>, ErrorBody> {
        self.process.wait_exit().await
    }

    /// Stop the process and release the readers even if the OS cannot confirm exit.
    pub async fn stop(mut self) -> Result<(), ErrorBody> {
        // Tokio clears the child ID after reaping. Never signal a reused PID.
        let Some(pid) = self.process.child.id() else {
            return Ok(());
        };
        send_sigterm(pid);
        if let Ok(result) = tokio::time::timeout(STOP_DEADLINE, self.wait_exit()).await {
            return result.map(|_| ());
        }

        tracing::warn!(
            pid,
            deadline_ms = STOP_DEADLINE.as_millis() as u64,
            "Core did not exit after SIGTERM. Sending SIGKILL."
        );
        self.process.child.start_kill().map_err(|error| {
            ErrorBody::new(
                ErrorCode::Io,
                format!("Cannot kill Xray (PID {pid}): {error}"),
            )
        })?;
        self.confirm_exit(REAP_DEADLINE).await
    }

    async fn confirm_exit(&mut self, deadline: Duration) -> Result<(), ErrorBody> {
        tokio::time::timeout(deadline, self.wait_exit())
            .await
            .map_err(|_| {
                ErrorBody::new(
                    ErrorCode::Io,
                    format!(
                        "Could not confirm Xray exit after SIGKILL (PID {}) within {deadline:?}",
                        self.process.pid
                    ),
                )
            })??;
        Ok(())
    }
}

impl XrayProcess {
    /// Temporary probes have no state to flush.
    pub(super) async fn kill(mut self) {
        let _ = self.child.kill().await;
    }

    async fn wait_for_startup(
        &mut self,
        config: Option<&str>,
        timeout: Duration,
    ) -> Result<(), ErrorBody> {
        let deadline = Instant::now() + timeout;
        let mut pending = self.listeners.clone();
        // Take stdin before racing Child::wait, which closes any attached input.
        let stdin = self.child.stdin.take();
        let setup = async {
            if let Some(config) = config {
                let mut input = stdin
                    .ok_or_else(|| tp_contract::error::internal("Missing probe core stdin"))?;
                let result = input.write_all(config.as_bytes()).await;
                drop(input); // Xray reads the JSON through EOF before opening its listeners.
                if let Err(error) = result {
                    if error.kind() == std::io::ErrorKind::BrokenPipe {
                        // Prefer the child's exit code and diagnostics to a broken pipe.
                        return std::future::pending().await;
                    }
                    return Err(ErrorBody::new(
                        ErrorCode::DatapathUnavailable,
                        format!("Failed to send probe configuration: {error}"),
                    ));
                }
            }
            wait_for_listeners(&mut pending).await;
            Ok(())
        };
        self.while_running(tokio::time::timeout_at(deadline, setup), Some(deadline))
            .await?
            .map_err(|_| self.not_ready_error(timeout, &pending))?
    }

    async fn while_running<T>(
        &mut self,
        operation: impl std::future::Future<Output = T>,
        deadline: Option<Instant>,
    ) -> Result<T, ErrorBody> {
        let result = tokio::select! {
            biased;
            code = self.wait_exit() => return Err(self.startup_error(code?, deadline).await),
            result = operation => result,
        };
        self.ensure_running(deadline).await?;
        Ok(result)
    }

    async fn ensure_running(&mut self, deadline: Option<Instant>) -> Result<(), ErrorBody> {
        if let Some(status) = self.child.try_wait().map_err(|error| {
            ErrorBody::new(ErrorCode::Io, format!("Cannot check Xray process: {error}"))
        })? {
            return Err(self.startup_error(status.code(), deadline).await);
        }
        Ok(())
    }

    async fn startup_error(&mut self, code: Option<i32>, deadline: Option<Instant>) -> ErrorBody {
        // A descendant can keep the output pipes open after the core exits.
        let limit = Instant::now() + Duration::from_millis(500);
        let _ = tokio::time::timeout_at(deadline.map_or(limit, |d| d.min(limit)), async {
            while self.readers.join_next().await.is_some() {}
        })
        .await;
        self.exited_early_error(code)
    }

    /// Only a successful wait proves that the child has exited and was reaped.
    async fn wait_exit(&mut self) -> Result<Option<i32>, ErrorBody> {
        let status = self.child.wait().await.map_err(|error| {
            ErrorBody::new(
                ErrorCode::Io,
                format!("Cannot wait for Xray (PID {}): {error}", self.pid),
            )
        })?;
        Ok(status.code())
    }

    fn recent_tail(&self) -> Vec<String> {
        match self.recent.lock() {
            Ok(lines) => lines.iter().cloned().collect(),
            // A poisoned reader lock indicates a reader panic. Return empty history instead of
            // panicking the daemon.
            Err(_) => Vec::new(),
        }
    }

    fn exited_early_error(&self, code: Option<i32>) -> ErrorBody {
        if self.recent_tail().iter().any(|line| geo_failure(line)) {
            return geo_error();
        }
        let code_text = code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        ErrorBody::new(
            ErrorCode::CoreExitedEarly,
            format!("Core exited during startup (exit code {code_text})"),
        )
        .with_detail(serde_json::json!({
            "exit_code": code,
            "pid": self.pid,
            "recent_output": self.recent_tail(),
        }))
    }

    fn not_ready_error(&self, deadline: Duration, pending: &[Listener]) -> ErrorBody {
        let pending_text = pending
            .iter()
            .map(|addr| addr.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!(
                "Core did not become ready within {deadline:?} (unreachable: {pending_text}, PID {} still running)",
                self.pid
            ),
        )
        .with_detail(serde_json::json!({
            "timeout_ms": deadline.as_millis() as u64,
            "pending_addrs": pending_text,
            "pid": self.pid,
            "recent_output": self.recent_tail(),
        }))
    }
}

/// Send SIGTERM to a child.
/// Tokio's start_kill sends SIGKILL and std does not provide arbitrary signal delivery. Use kill(2)
/// with the PID.
fn send_sigterm(pid: u32) {
    #[cfg(unix)]
    {
        // SAFETY: kill(2) operates on the supplied PID and signal without memory accesses.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
    }
}

#[derive(Clone)]
enum Listener {
    Tcp(SocketAddr),
    Api(PathBuf),
}

impl std::fmt::Display for Listener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp(addr) => addr.fmt(f),
            Self::Api(_) => f.write_str("private API socket"),
        }
    }
}

impl Listener {
    fn check_available(&self) -> Result<(), ErrorBody> {
        match self {
            Self::Tcp(addr) => {
                std::net::TcpListener::bind(addr).map_err(|error| {
                    ErrorBody::new(
                        ErrorCode::DatapathUnavailable,
                        format!("Cannot bind Xray listener {addr}: {error}"),
                    )
                })?;
            }
            Self::Api(path) => {
                // Never remove an existing socket, file or symlink on behalf of the caller.
                if !path.is_absolute()
                    || !path
                        .symlink_metadata()
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                {
                    return Err(ErrorBody::new(
                        ErrorCode::DatapathUnavailable,
                        "Xray API socket path is unavailable",
                    ));
                }
            }
        }
        Ok(())
    }

    async fn is_connectable(&self) -> bool {
        let connect = async {
            match self {
                Self::Tcp(addr) => tokio::net::TcpStream::connect(*addr).await.is_ok(),
                Self::Api(path) => tokio::net::UnixStream::connect(path).await.is_ok(),
            }
        };
        tokio::time::timeout(CONNECT_ATTEMPT_DEADLINE, connect)
            .await
            .unwrap_or(false)
    }
}

/// Retain pending addresses across attempts, including when the deadline interrupts a probe.
async fn wait_for_listeners(pending: &mut Vec<Listener>) {
    while !pending.is_empty() {
        for i in (0..pending.len()).rev() {
            if pending[i].is_connectable().await {
                pending.remove(i);
            }
        }
        if !pending.is_empty() {
            tokio::time::sleep(READY_RETRY).await;
        }
    }
}

async fn read_output(
    reader: impl AsyncRead + Unpin,
    stream: &'static str,
    logs: Option<SessionLogs>,
    recent: Arc<Mutex<VecDeque<String>>>,
) {
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(text)) = lines.next_line().await {
        if let Some((sender, level)) = &logs {
            let line = parse_log_line(&text, stream);
            forward_to_tracing(&line, *level);
            let _ = sender.send(line);
        }
        if let Ok(mut recent) = recent.lock() {
            if recent.len() == RECENT_LINES {
                recent.pop_front();
            }
            recent.push_back(text);
        }
    }
}

/// Map a core output line into a contract LogLine.
/// Xray prefixes severity with [Info], [Warning], [Error] or [Debug]. Use Info for unrecognized
/// lines so ordinary output does not appear as an error.
fn parse_log_line(text: &str, stream: &str) -> LogLine {
    LogLine {
        ts_ms: now_ms(),
        level: detect_level(text),
        target: format!("xray.{stream}"),
        message: text.to_string(),
    }
}

fn detect_level(text: &str) -> LogLevel {
    let lower = text.to_ascii_lowercase();
    if lower.contains("[error]") || lower.contains("failed") || lower.contains("panic") {
        LogLevel::Error
    } else if lower.contains("[warning]") || lower.contains("[warn]") {
        LogLevel::Warn
    } else if lower.contains("[debug]") {
        LogLevel::Debug
    } else {
        LogLevel::Info
    }
}

/// Forward every line to tracing at debug verbosity. Otherwise forward only warnings and errors to
/// limit the log volume on long runs.
fn forward_to_tracing(line: &LogLine, level: LogLevel) {
    match line.level {
        LogLevel::Error => tracing::error!(target = %line.target, "{}", line.message),
        LogLevel::Warn => tracing::warn!(target = %line.target, "{}", line.message),
        LogLevel::Info if level == LogLevel::Debug => {
            tracing::debug!(target = %line.target, "{}", line.message)
        }
        LogLevel::Debug if level == LogLevel::Debug => {
            tracing::debug!(target = %line.target, "{}", line.message)
        }
        _ => {}
    }
}

fn execution_error(binary: &Path, error: std::io::Error) -> ErrorBody {
    let message = format!("Could not execute {}: {error}", binary.display());
    match error.raw_os_error() {
        Some(libc::ENOENT | libc::EACCES | libc::ENOEXEC) => xray_unavailable(message),
        #[cfg(target_os = "macos")]
        Some(libc::EBADARCH | libc::EBADMACHO | libc::EBADEXEC) => xray_unavailable(message),
        _ => ErrorBody::new(ErrorCode::DatapathUnavailable, message),
    }
}

/// Read the first line of xray version or return an error if none was observed.
async fn read_version(xray_bin: &Path) -> Result<String, ErrorBody> {
    let probe = Command::new(xray_bin)
        .arg("version")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(VERSION_DEADLINE, probe)
        .await
        .map_err(|_| {
            // Bound the child lifetime in case the executable ignores the version subcommand or is not
            // Xray.
            ErrorBody::new(
                ErrorCode::DatapathUnavailable,
                format!(
                    "{} version did not return within {VERSION_DEADLINE:?}",
                    xray_bin.display()
                ),
            )
        })?;
    let output = output.map_err(|e| execution_error(xray_bin, e))?;
    if !output.status.success() {
        // A signal can interrupt a healthy executable. Only suggest repair for clear failures.
        return Err(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("{} version failed: {}", xray_bin.display(), output.status),
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if first.is_empty() {
        return Err(xray_unavailable(format!(
            "{} version produced no output",
            xray_bin.display()
        )));
    }
    Ok(first.to_string())
}

/// Runs after fork in the child. Leave error formatting to the parent when spawn returns.
fn clear_cloexec(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: F_GETFD and F_SETFD operate on flags and use no pointers.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
// Hold a std lock across await deliberately: writing an executable fixture and forking on another
// test thread must not overlap. This is OS-level descriptor inheritance, not Tokio task ordering.
// See FIXTURE_LOCK.
#[allow(clippy::await_holding_lock)]
mod tests {
    use super::*;
    use crate::probe::{ProbePlan, ProbeTarget, Prober};
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use tp_contract::model::NodeId;

    /// Tests that spawn processes must hold this lock until completion.
    /// libtest runs tests on separate threads. A concurrent fork can inherit another test's
    /// writable script descriptor and cause exec to fail with ETXTBSY (seen twice in CI). Renaming
    /// the file does not change its inode. Serialize fixture writes and forks. A prebuilt fixture
    /// binary could avoid runtime writes, but CARGO_BIN_EXE_* would require moving these cases to
    /// integration tests.
    static FIXTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serialize_process_spawning() -> std::sync::MutexGuard<'static, ()> {
        // Recover from a poisoned lock. A prior failed test does not affect the resource being
        // serialized.
        FIXTURE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Write an executable core fixture.
    /// Handle version and exit because start() probes the executable. Bind the returned guard to a
    /// variable such as _serial. Using a bare underscore immediately drops the guard. See
    /// [`FIXTURE_LOCK`].
    fn fake_core(
        dir: &Path,
        name: &str,
        body: &str,
    ) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let serial = serialize_process_spawning();
        let path = dir.join(name);
        let tmp = dir.join(format!("{name}.tmp"));
        {
            let mut file = std::fs::File::create(&tmp).unwrap();
            let script = format!(
                "#!/bin/sh\nif [ \"$1\" = \"version\" ]; then echo 'fake-xray {name} 0.0.1'; exit 0; fi\n{body}\n"
            );
            file.write_all(script.as_bytes()).unwrap();
            file.sync_all().unwrap();
        }
        let mut perms = std::fs::metadata(&tmp).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&tmp, perms).unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        (path, serial)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tp-xray-{tag}-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spec<'fd>(bin: PathBuf, config: PathBuf, socks: SocketAddr) -> DatapathSpec<'fd> {
        DatapathSpec {
            xray_bin: bin,
            config_path: config,
            api_socket: None,
            required_addrs: vec![socks],
            log_level: LogLevel::Info,
            tun_fd: None,
        }
    }

    fn free_addr() -> SocketAddr {
        std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
    }

    fn free_pair() -> (SocketAddr, SocketAddr) {
        let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        (first.local_addr().unwrap(), free_addr())
    }

    // The child owns these listeners. Open them one at a time without printing any output.
    fn silent_core(
        dir: &Path,
        ports: &[SocketAddr],
        api: bool,
    ) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let ports: Vec<u16> = ports.iter().map(SocketAddr::port).collect();
        fake_core(
            dir,
            "fake-xray-silent",
            &format!(
                r#"exec python3 -c '
import os, signal, socket, sys, time
if sys.stdin.read():
    os.close(1)
    os.close(2)
listeners = []
for port in {ports:?}:
    time.sleep(0.1)
    listener = socket.socket()
    listener.bind(("127.0.0.1", port))
    listener.listen()
    listeners.append(listener)
if {api}:
    time.sleep(0.1)
    api = socket.socket(socket.AF_UNIX)
    api.bind("api.sock")
    api.listen()
signal.pause()
'"#,
                api = u8::from(api)
            ),
        )
    }

    #[tokio::test]
    async fn quiet_core_can_open_required_listeners_at_different_times() {
        let dir = temp_dir("silent");
        let socks = free_addr();
        let api = dir.join("api.sock");
        let (bin, _serial) = silent_core(&dir, &[socks], true);
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let mut spec = spec(bin, cfg, socks);
        spec.api_socket = Some(&api);
        let mut dp = start(&spec).await.unwrap();
        let at = dp.wait_ready_within(Duration::from_secs(5)).await.unwrap();
        assert!(at > 1_700_000_000_000);
        assert_eq!(dp.wait_ready().await.unwrap(), at);
        assert!(dp.version().starts_with("fake-xray"));
        assert!(Listener::Api(api).is_connectable().await);
        assert!(Listener::Tcp(socks).is_connectable().await);

        // Simulate the daemon disappearing. Closing the pipe must interrupt startup
        // even when the core is idle and never writes to stdout or stderr.
        drop(dp.process._proxy_guard.as_mut().unwrap().stdin.take());
        let stalled_commit = std::future::pending::<()>();
        let error = tokio::time::timeout(Duration::from_secs(2), dp.during_startup(stalled_commit))
            .await
            .expect("child exit should interrupt the commit")
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::CoreExitedEarly);
        assert_eq!(
            dp.wait_ready().await.unwrap_err().code,
            ErrorCode::CoreExitedEarly
        );
        dp.stop().await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn api_alone_is_sufficient_and_existing_sockets_are_not_reused() {
        let dir = temp_dir("unix");
        let api = dir.join("api.sock");
        let (bin, _serial) = silent_core(&dir, &[], true);
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let spec = DatapathSpec {
            xray_bin: bin,
            config_path: cfg,
            api_socket: Some(&api),
            required_addrs: Vec::new(),
            log_level: LogLevel::Info,
            tun_fd: None,
        };
        let mut dp = start(&spec).await.unwrap();
        dp.wait_ready_within(Duration::from_secs(5)).await.unwrap();
        let err = start(&spec).await.err().expect("occupied socket");
        assert_eq!(err.code, ErrorCode::DatapathUnavailable);
        assert!(Listener::Api(api).is_connectable().await);
        dp.stop().await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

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
        let _serial = serialize_process_spawning();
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
        let _serial = serialize_process_spawning();
        let prober = Prober::new("http://127.0.0.1/").unwrap();
        let missing = probe_plan("/dev/null/missing-xray".into());
        let mut bad_dir = probe_plan("/usr/bin/false".into());
        bad_dir.working_dir = "/dev/null".into();
        for plan in [missing, bad_dir] {
            let error = prober.run(&plan, |_| async {}).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::DatapathUnavailable);
        }
    }

    #[tokio::test]
    async fn probe_waits_for_staggered_listeners_even_after_output_eof() {
        let dir = temp_dir("probe-eof");
        let (first, second) = free_pair();
        let (bin, _serial) = silent_core(&dir, &[first, second], false);
        let core = start_probe(
            &bin,
            &dir,
            "{}",
            vec![first, second],
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert!(
            Listener::Tcp(first).is_connectable().await
                && Listener::Tcp(second).is_connectable().await
        );
        let pid = core.pid;
        // Automatic probes can be cancelled by a session change during a measurement.
        drop(core);
        tokio::time::timeout(Duration::from_secs(3), async {
            while process_alive(pid) {
                tokio::time::sleep(READY_RETRY).await;
            }
        })
        .await
        .expect("cancelled probe must release its child");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn probe_releases_its_listener_when_the_daemon_pipe_closes() {
        let dir = temp_dir("probe-crash");
        let addr = free_addr();
        let (bin, _serial) = silent_core(&dir, &[addr], false);
        let mut core = start_probe(&bin, &dir, "{}", vec![addr], Duration::from_secs(5))
            .await
            .unwrap();
        // Keep the process handle alive so kill_on_drop cannot mask a missing guard.
        drop(core._proxy_guard.as_mut().unwrap().stdin.take());
        tokio::time::timeout(Duration::from_secs(2), core.wait_exit())
            .await
            .expect("probe survived the daemon")
            .unwrap();
        assert!(!Listener::Tcp(addr).is_connectable().await);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn probe_deadline_covers_stalled_input_and_missing_listeners() {
        let dir = temp_dir("probe-timeout");
        let (bin, _serial) = fake_core(&dir, "fake-xray", "exec sleep 60");
        for config in ["{}".to_owned(), " ".repeat(2 * 1024 * 1024)] {
            let error = tokio::time::timeout(
                Duration::from_secs(2),
                start_probe(
                    &bin,
                    &dir,
                    &config,
                    vec![free_addr()],
                    Duration::from_millis(50),
                ),
            )
            .await
            .expect("startup must be bounded")
            .err()
            .expect("probe must time out");
            assert_eq!(error.code, ErrorCode::DatapathUnavailable);
            let pid = error.detail.unwrap()["pid"].as_u64().unwrap() as u32;
            assert!(!process_alive(pid));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn diagnostic_drain_respects_the_remaining_startup_budget() {
        let _serial = serialize_process_spawning();
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "echo 'malformed config' >&2; exit 23"]);
        let mut core = launch(cmd, vec![Listener::Tcp(free_addr())], None, None).unwrap();
        assert_eq!(core.wait_exit().await.unwrap(), Some(23));
        while core.readers.join_next().await.is_some() {}
        // Stand in for a descendant holding an output pipe open after Xray exits.
        core.readers.spawn(std::future::pending());
        let error = tokio::time::timeout(
            Duration::from_millis(300),
            core.wait_for_startup(None, Duration::from_millis(20)),
        )
        .await
        .expect("diagnostic drain exceeded the startup budget")
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::CoreExitedEarly);
        let detail = error.detail.unwrap();
        assert_eq!(detail["exit_code"], 23);
        assert_eq!(detail["recent_output"][0], "malformed config");
    }

    #[tokio::test]
    async fn ready_requires_every_required_addr_to_accept() {
        let dir = temp_dir("multi");
        let (socks, second) = free_pair();
        let api = dir.join("api.sock");
        let (bin, _serial) = silent_core(&dir, &[socks], false);
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let mut spec = spec(bin, cfg, socks);
        spec.required_addrs.push(second);
        spec.api_socket = Some(&api);
        let mut dp = start(&spec).await.unwrap();
        let err = dp
            .wait_ready_within(Duration::from_secs(2))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::DatapathUnavailable);
        assert_eq!(
            err.detail.unwrap()["pending_addrs"],
            format!("{second}, private API socket")
        );
        dp.stop().await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn preexisting_listener_cannot_make_an_unrelated_child_ready() {
        let dir = temp_dir("occupied");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (bin, _serial) = fake_core(&dir, "fake-xray", "exit 1");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let mut spec = spec(bin, cfg, free_addr());
        spec.required_addrs.push(addr);
        let error = start(&spec).await.err().expect("occupied TCP address");
        assert_eq!(error.code, ErrorCode::DatapathUnavailable);
        assert!(error.message.contains(&addr.to_string()));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A child that dies before listening must report its status immediately, distinct from a
    /// readiness timeout.
    #[tokio::test]
    async fn early_exit_is_reported_with_the_real_exit_code() {
        let dir = temp_dir("exit");
        let (bin, _serial) = fake_core(&dir, "fake-xray-dies", "echo 'boom: bad config'\nexit 3");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        // Use an unused listener port.
        let addr = free_addr();

        let mut dp = start(&spec(bin, cfg, addr)).await.unwrap();
        let started = std::time::Instant::now();
        let err = dp
            .wait_ready_within(Duration::from_secs(10))
            .await
            .unwrap_err();
        let spent = started.elapsed();

        assert_eq!(err.code, ErrorCode::CoreExitedEarly);
        assert!(
            spent < Duration::from_secs(3),
            "must return on process exit before deadline, elapsed {spent:?}"
        );
        let detail = err.detail.expect("expected structured detail");
        assert_eq!(detail["exit_code"], 3, "exit code must match the process");
        let recent = detail["recent_output"].as_array().unwrap();
        assert!(
            recent
                .iter()
                .any(|l| l.as_str().unwrap_or("").contains("boom")),
            "must include the last lines of core output"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Missing executable reports DatapathUnavailable.
    #[tokio::test]
    async fn start_fails_for_a_missing_binary() {
        // Even an attempted fork for a nonexistent path can inherit other tests' fixture
        // descriptors, so take the same lock.
        let _serial = serialize_process_spawning();
        let dir = temp_dir("missing");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let err = start(&spec(dir.join("nope"), cfg, "127.0.0.1:1".parse().unwrap()))
            .await
            .err()
            .expect("missing executable must fail to start");
        assert_eq!(err.code, ErrorCode::DatapathUnavailable);
        assert_eq!(err.detail.unwrap()["reason"], "xray_unavailable");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn interrupted_version_check_does_not_suggest_reinstallation() {
        let _serial = serialize_process_spawning();
        let dir = temp_dir("interrupted-version");
        let binary = dir.join("xray");
        std::fs::write(&binary, "#!/bin/sh\nkill -TERM $$\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = read_version(&binary).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::DatapathUnavailable);
        assert!(error.detail.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_executable_and_temporary_spawn_errors_have_different_guidance() {
        let error =
            |errno| execution_error(Path::new("xray"), std::io::Error::from_raw_os_error(errno));
        assert_eq!(
            error(libc::ENOEXEC).detail.unwrap()["reason"],
            "xray_unavailable"
        );
        assert!(error(libc::EAGAIN).detail.is_none());
    }

    /// A live core that never listens reports DatapathUnavailable at the deadline.
    #[tokio::test]
    async fn alive_but_not_listening_times_out_as_unavailable() {
        let dir = temp_dir("quiet");
        let (bin, _serial) = fake_core(&dir, "fake-xray-quiet", "exec tail -f /dev/null");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let addr = free_addr();

        let mut dp = start(&spec(bin, cfg, addr)).await.unwrap();
        let err = dp
            .wait_ready_within(Duration::from_millis(300))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::DatapathUnavailable, "actual: {err:?}");
        assert!(err.message.contains("did not become ready"));
        dp.stop().await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Verify stop() removes the process using kill(pid, 0). ESRCH means no such process.
    #[tokio::test]
    async fn stop_leaves_no_process_behind() {
        let dir = temp_dir("stop");
        let (bin, _serial) = fake_core(&dir, "fake-xray-term", "echo 'up'\nexec tail -f /dev/null");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let addr = free_addr();

        let dp = start(&spec(bin, cfg, addr)).await.unwrap();
        let pid = dp.pid();
        assert!(process_alive(pid), "new child must be alive");

        dp.stop().await.unwrap();
        assert!(!process_alive(pid), "child must be gone after stop()");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unconfirmed_exit_times_out_without_marking_the_child_reaped() {
        let dir = temp_dir("reap");
        let (bin, _serial) = fake_core(&dir, "fake-xray-live", "exec tail -f /dev/null");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let mut core = start(&spec(bin, cfg, free_addr())).await.unwrap();

        // A live child stands in for a process whose exit the kernel has not confirmed.
        let error = tokio::time::timeout(
            Duration::from_secs(1),
            core.confirm_exit(Duration::from_millis(20)),
        )
        .await
        .expect("exit confirmation must be bounded")
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        assert!(error.message.contains("SIGKILL"));
        assert_eq!(core.process.child.id(), Some(core.pid()));
        core.stop().await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A child ignoring SIGTERM must be killed at the deadline and reaped before disconnect
    /// completes.
    #[tokio::test]
    async fn stop_escalates_to_sigkill_when_sigterm_is_ignored() {
        let dir = temp_dir("kill");
        // signal.pause waits without sleeps. Print a readiness event after installing the SIGTERM
        // handler so the test cannot call stop too early.
        let (bin, _serial) = fake_core(
            &dir,
            "fake-xray-stubborn",
            "echo 'up'\nexec python3 -c \"import signal,sys; signal.signal(signal.SIGTERM, signal.SIG_IGN); print('term-ignored', flush=True); signal.pause()\"",
        );
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let addr = free_addr();

        let dp = start(&spec(bin, cfg, addr)).await.unwrap();
        let pid = dp.pid();

        // Wait for the child's event confirming it is ignoring SIGTERM. Timeout bounds failure.
        let mut logs = dp.logs();
        let ignored = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match logs.recv().await {
                    Ok(line) if line.message.contains("term-ignored") => return true,
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
        })
        .await;
        assert!(
            matches!(ignored, Ok(true)),
            "fixture must install the handler that ignores SIGTERM: {ignored:?}"
        );

        let started = std::time::Instant::now();
        dp.stop().await.unwrap();
        let spent = started.elapsed();
        assert!(!process_alive(pid), "child must be gone after forced stop");
        assert!(
            spent >= STOP_DEADLINE,
            "SIGTERM was ignored, so forced stop must wait for the deadline, elapsed {spent:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn replacement_passes_json_only_on_stdin_and_redacts_child_failures() {
        let dir = temp_dir("rules");
        let api = dir.join("private api.sock");
        let (bin, _serial) = fake_core(
            &dir,
            "fake-xray",
            r#"
set -eu
[ "$#" = 4 ] && [ "$1" = api ] && [ "$2" = adrules ] || exit 1
[ "$3" = "--server=unix://${0%/*}/private api.sock" ] && [ "$4" = stdin: ] || exit 1
input=$(cat)
echo "$input"
echo "$input" >&2
[ "$input" = '{"routing":{"rules":[]}}' ]
"#,
        );
        replace_rules(&bin, &api, r#"{"routing":{"rules":[]}}"#)
            .await
            .unwrap();
        let err = replace_rules(&bin, &api, "private-example")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::DatapathUnavailable);
        assert!(err.detail.is_none());
        assert!(!err.message.contains("private-example"));
        assert!(replace_rules(&bin, Path::new("relative.sock"), "{}")
            .await
            .is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn replacement_deadline_covers_stalled_stdin_and_wait() {
        let dir = temp_dir("stalled");
        let api = dir.join("api.sock");
        let (bin, _serial) = fake_core(&dir, "fake-xray", "exec sleep 60");
        let large = " ".repeat(2 * 1024 * 1024);
        let (write, wait) = tokio::join!(
            replace_rules(&bin, &api, &large),
            replace_rules(&bin, &api, "{}")
        );
        for result in [write, wait] {
            assert!(result.unwrap_err().message.contains("Timed out"));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Invalid configurations must yield ConfigInvalid and preserve Xray's own diagnostic.
    #[tokio::test]
    async fn validate_config_reports_config_invalid() {
        let dir = temp_dir("validate");
        let (bin, _serial) = fake_core(
            &dir,
            "fake-xray-test",
            "echo 'invalid: missing inbounds' >&2\nexit 23",
        );
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let err = validate_config(&bin, &cfg).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(
            err.message.contains("missing inbounds"),
            "actual: {}",
            err.message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn validate_config_accepts_a_zero_exit() {
        let dir = temp_dir("validate-ok");
        let (bin, _serial) = fake_core(&dir, "fake-xray-ok", "exit 0");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        assert!(validate_config(&bin, &cfg).await.is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Probe process existence with kill(pid, 0).
    fn process_alive(pid: u32) -> bool {
        #[cfg(unix)]
        unsafe {
            libc::kill(pid as libc::pid_t, 0) == 0
        }
        #[cfg(not(unix))]
        {
            let _ = pid;
            false
        }
    }

    #[test]
    fn log_level_detection_is_conservative() {
        assert_eq!(detect_level("2025/01/01 [Error] boom"), LogLevel::Error);
        assert_eq!(detect_level("2025/01/01 [Warning] hmm"), LogLevel::Warn);
        assert_eq!(detect_level("2025/01/01 [Debug] detail"), LogLevel::Debug);
        // Use Info for an unrecognized line so ordinary output is not presented as an error.
        assert_eq!(detect_level("2025/01/01 started"), LogLevel::Info);
    }

    #[tokio::test]
    async fn only_the_core_inherits_the_tunnel_descriptor() {
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;

        let dir = temp_dir("tun");
        let (bin, _serial) = fake_core(
            &dir,
            "fake-xray-tun",
            r#"exec python3 -c 'import os; os.write(int(os.environ["XRAY_TUN_FD"]), b"x")'"#,
        );
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let (tunnel, mut peer) = UnixStream::pair().unwrap();
        let mut spec = spec(bin, cfg, free_addr());
        spec.tun_fd = Some(tunnel.as_fd());
        let mut core = start(&spec).await.unwrap();
        assert!(core.process._proxy_guard.is_none());
        assert_eq!(core.wait_exit().await.unwrap(), Some(0));
        // SAFETY: F_GETFD only reads descriptor flags. The parent still owns the socket.
        let flags = unsafe { libc::fcntl(tunnel.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0);
        assert_ne!(
            flags & libc::FD_CLOEXEC,
            0,
            "another child could inherit the tunnel"
        );
        drop(tunnel);
        let mut received = [0];
        std::io::Read::read_exact(&mut peer, &mut received).unwrap();
        assert_eq!(&received, b"x");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn clear_cloexec_rejects_an_invalid_fd() {
        assert!(clear_cloexec(-1).is_err());
        // An unlikely-to-be-open descriptor must produce an error.
        assert!(clear_cloexec(1_000_000).is_err());
    }
}
