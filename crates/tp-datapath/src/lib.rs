//! Xray subprocess startup, event-driven readiness detection and shutdown.
//!
//! # Readiness
//!
//! A successful connection to the required port is the only signal independent of Xray's log
//! format. When we attempt that connection affects both startup latency and error reporting.
//!
//! * Polling every 50 ms adds an average of half an interval. A process exit may go undetected
//!   until the next attempt or deadline, leaving the user to investigate a misleading readiness
//!   timeout.
//! * Try a connection each time Xray emits an output line, including its startup message. EOF on
//!   both stdout and stderr signals that there can be no further output. If Xray exits before it
//!   becomes ready, report [`ErrorCode::CoreExitedEarly`] with the exit code and last output lines.
//!
//! The `select!` deadline bounds failure time. Readiness checks have no polling interval.
//!
//! # Shutdown
//!
//! Send SIGTERM first so Xray can close its listeners and connections. The kernel can stall when
//! closing a long-lived connection. If Xray is still running at the deadline, escalate to SIGKILL
//! and reap the child. A process that exits earlier needs no additional wait.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{broadcast, mpsc};
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{LogLevel, LogLine};

/// Default deadline for readiness. A live listener timeout is DatapathUnavailable, distinct from
/// CoreExitedEarly.
pub const READY_DEADLINE: Duration = Duration::from_secs(15);

/// Maximum wait after SIGTERM before escalating to SIGKILL.
pub const STOP_DEADLINE: Duration = Duration::from_secs(5);

/// Bound xray version in case the binary ignores the subcommand and stays running.
const VERSION_DEADLINE: Duration = Duration::from_secs(10);

/// Bound the xray run -test preflight, which must also terminate.
const CONFIG_TEST_DEADLINE: Duration = Duration::from_secs(20);

/// Number of recent lines retained for CoreExitedEarly diagnostics.
const RECENT_LINES: usize = 20;

/// Defensive timeout for a single local connection attempt.
const CONNECT_ATTEMPT_DEADLINE: Duration = Duration::from_millis(250);

const LOG_CHANNEL_CAPACITY: usize = 512;

/// Inputs needed to launch a datapath instance.
#[derive(Debug, Clone)]
pub struct DatapathSpec {
    /// Absolute path to the Xray executable.
    pub xray_bin: PathBuf,
    pub config_path: PathBuf,
    /// Required SOCKS listener for proxy-mode readiness.
    pub socks_addr: SocketAddr,
    /// Additional listeners required for readiness, including the proxy-mode StatsService API.
    /// Xray listeners can become ready at different times. Waiting only for SOCKS can allow an
    /// initial stats connection to fail, leaving the entire session without measurements.
    pub required_addrs: Vec<SocketAddr>,
    /// The chosen verbosity controls forwarding core output to tracing. tp-xrayconf writes Xray's
    /// own loglevel to its configuration.
    pub log_level: LogLevel,
    /// Optional utun descriptor passed to Xray via XRAY_TUN_FD. In TUN mode the helper owns network
    /// configuration. Proxy mode uses None.
    pub tun_fd: Option<std::os::fd::RawFd>,
}

/// Readiness observations: PID from spawn, version from xray version, timestamp from the clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyInfo {
    pub pid: u32,
    pub version: String,
    pub ready_at_ms: u64,
}

/// A running or recently exited datapath process.
pub struct RunningDatapath {
    child: Child,
    pid: u32,
    version: String,
    ready_at_ms: Option<u64>,
    /// Observed exit status. Some means the child has exited and was reaped.
    exited: Option<Option<i32>>,
    socks_addr: SocketAddr,
    /// Required listener addresses with SOCKS first and duplicates removed. All have accepted a
    /// connection when ReadyInfo is returned.
    ready_addrs: Vec<SocketAddr>,
    log_tx: broadcast::Sender<LogLine>,
    recent: Arc<Mutex<VecDeque<String>>>,
    /// Each output line sends one tick. recv() returns None once both reader tasks have finished.
    ticks: mpsc::UnboundedReceiver<()>,
    /// Whether all output has already been drained, to avoid waiting twice on error paths.
    drained: bool,
    readers: Vec<tokio::task::JoinHandle<()>>,
}

/// Return immediately after spawn. Call [`RunningDatapath::wait_ready`] to confirm readiness.
pub async fn start(spec: &DatapathSpec) -> Result<RunningDatapath, ErrorBody> {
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

    // Check SOCKS first, then the remaining distinct listener addresses.
    let mut ready_addrs = vec![spec.socks_addr];
    for addr in &spec.required_addrs {
        if !ready_addrs.contains(addr) {
            ready_addrs.push(*addr);
        }
    }

    let mut cmd = Command::new(&spec.xray_bin);
    cmd.arg("run").arg("-c").arg(&spec.config_path);
    // Pass the helper's utun descriptor in XRAY_TUN_FD. The helper configures the interface and
    // routes. Proxy mode has no descriptor.
    if let Some(fd) = spec.tun_fd {
        // Clear FD_CLOEXEC before spawn. The daemon sets it when receiving the descriptor to avoid
        // accidental inheritance, but Xray must inherit this descriptor across exec. An invalid
        // inherited number produces a misleading missing-device error. See docs/macos.md.
        clear_cloexec(fd)?;
        cmd.env("XRAY_TUN_FD", fd.to_string());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Kill the child when the owning handle is dropped, even if stop was omitted.
        .kill_on_drop(true);
    // Use the configuration directory as Xray's working directory so it can find relative assets
    // such as geoip.dat and geosite.dat.
    if let Some(dir) = spec.config_path.parent() {
        if !dir.as_os_str().is_empty() {
            cmd.current_dir(dir);
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("Could not execute {}: {e}", spec.xray_bin.display()),
        )
    })?;
    let pid = child.id().ok_or_else(|| {
        // Treat a successful spawn without a PID as an internal error. Never invent a PID.
        ErrorBody::new(
            ErrorCode::Internal,
            "Process spawned but its PID is unavailable",
        )
    })?;

    let (log_tx, _) = broadcast::channel(LOG_CHANNEL_CAPACITY);
    let (tick_tx, ticks) = mpsc::unbounded_channel();
    let recent = Arc::new(Mutex::new(VecDeque::with_capacity(RECENT_LINES)));
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(spawn_reader(
            out,
            "stdout",
            log_tx.clone(),
            tick_tx.clone(),
            recent.clone(),
            spec.log_level,
        ));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(spawn_reader(
            err,
            "stderr",
            log_tx.clone(),
            tick_tx,
            recent.clone(),
            spec.log_level,
        ));
    }

    Ok(RunningDatapath {
        child,
        pid,
        version,
        ready_at_ms: None,
        exited: None,
        socks_addr: spec.socks_addr,
        ready_addrs,
        log_tx,
        recent,
        ticks,
        drained: false,
        readers,
    })
}

/// Run `xray run -test -c <config>` to have Xray validate its configuration.
/// Preflight before launching the regular process so an invalid configuration can be reported as
/// [`ErrorCode::ConfigInvalid`] with the core's explanation.
pub async fn validate_config(xray_bin: &Path, config_path: &Path) -> Result<(), ErrorBody> {
    let output = tokio::time::timeout(
        CONFIG_TEST_DEADLINE,
        Command::new(xray_bin)
            .arg("run")
            .arg("-test")
            .arg("-c")
            .arg(config_path)
            .stdin(Stdio::null())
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
    .map_err(|e| {
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("Could not execute {}: {e}", xray_bin.display()),
        )
    })?;

    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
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

impl RunningDatapath {
    pub fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    /// First line from xray version.
    pub fn version(&self) -> Option<String> {
        Some(self.version.clone())
    }

    /// Listener readiness time in epoch milliseconds. None means readiness has not been observed.
    pub fn ready_at_ms(&self) -> Option<u64> {
        self.ready_at_ms
    }

    /// Subscribe to core logs. Slow consumers do not block readiness checks.
    pub fn logs(&self) -> broadcast::Receiver<LogLine> {
        self.log_tx.subscribe()
    }

    /// Wait for all required listeners using output events.
    /// All SOCKS and required_addrs listeners must accept a connection. Each core output line
    /// triggers a check of only the remaining addresses, so the last listener determines readiness.
    pub async fn wait_ready(&mut self) -> Result<ReadyInfo, ErrorBody> {
        self.wait_ready_within(READY_DEADLINE).await
    }

    /// Like [`Self::wait_ready`], with a caller-supplied deadline.
    pub async fn wait_ready_within(&mut self, deadline: Duration) -> Result<ReadyInfo, ErrorBody> {
        if let Some(at) = self.ready_at_ms {
            return Ok(self.ready_info(at));
        }
        if let Some(code) = self.exited {
            return Err(self.exited_early_error(code));
        }
        // Remove each address as soon as it accepts a connection.
        let mut pending = self.ready_addrs.clone();
        // Check every address once up front: a listener may have opened between spawn and this
        // wait.
        if probe_all(&mut pending).await {
            return Ok(self.mark_ready(now_ms()));
        }

        let outcome = {
            let child = &mut self.child;
            let ticks = &mut self.ticks;
            let deadline_at = tokio::time::Instant::now() + deadline;
            loop {
                tokio::select! {
                    biased;
                    // Return the actual exit status immediately when the child exits.
                    status = child.wait() => {
                        break WaitOutcome::Exited(status.ok().and_then(|s| s.code()));
                    }
                    // A new output line triggers one check of each pending address.
                    event = ticks.recv() => {
                        if probe_all(&mut pending).await {
                            break WaitOutcome::Ready(now_ms());
                        }
                        if event.is_none() {
                            // Both output streams reached EOF. Check for the exit status once more.
                            let code = child.wait().await.ok().and_then(|s| s.code());
                            break WaitOutcome::Exited(code);
                        }
                    }
                    // At the deadline, distinguish an unready listener on a live process from an
                    // early process exit.
                    _ = tokio::time::sleep_until(deadline_at) => break WaitOutcome::NotReady,
                }
            }
        };

        match outcome {
            WaitOutcome::Ready(at) => Ok(self.mark_ready(at)),
            WaitOutcome::Exited(code) => {
                // A child can exit before its readers finish appending the final output. Wait up to
                // 500 ms to include those diagnostics.
                self.drain_output().await;
                self.exited = Some(code);
                Err(self.exited_early_error(code))
            }
            WaitOutcome::NotReady => Err(self.not_ready_error(deadline, &pending)),
        }
    }

    /// Wait for the readers to drain their pipes. Exit closes both pipes.
    async fn drain_output(&mut self) {
        if self.drained {
            return;
        }
        self.drained = true;
        let _ = tokio::time::timeout(Duration::from_millis(500), async {
            while self.ticks.recv().await.is_some() {}
        })
        .await;
    }

    /// Wait for natural or signaled exit and return the observed status.
    /// Observe process exit or EOF on both output streams without periodic checks. The supervisor
    /// can then publish an unexpected exit immediately.
    pub async fn wait_exit(&mut self) -> Option<i32> {
        if let Some(code) = self.exited {
            return code;
        }
        loop {
            tokio::select! {
                biased;
                status = self.child.wait() => {
                    let code = status.ok().and_then(|s| s.code());
                    self.exited = Some(code);
                    return code;
                }
                event = self.ticks.recv() => {
                    if event.is_none() {
                        // Both streams reached EOF. Reap the child and obtain its status.
                        let code = self.child.wait().await.ok().and_then(|s| s.code());
                        self.exited = Some(code);
                        return code;
                    }
                }
            }
        }
    }

    /// Stop and reap the process, from SIGTERM to SIGKILL at the deadline.
    pub async fn stop(mut self) -> Result<(), ErrorBody> {
        if self.exited.is_none() {
            send_sigterm(self.pid);
            match tokio::time::timeout(STOP_DEADLINE, self.child.wait()).await {
                Ok(status) => {
                    self.exited = Some(status.ok().and_then(|s| s.code()));
                }
                Err(_) => {
                    // A stalled core must still terminate before the UI can confirm disconnect.
                    tracing::warn!(
                        pid = self.pid,
                        deadline_ms = STOP_DEADLINE.as_millis() as u64,
                        "Core did not exit after SIGTERM. Sending SIGKILL."
                    );
                    let _ = self.child.start_kill();
                    let status = self.child.wait().await;
                    self.exited = Some(status.ok().and_then(|s| s.code()));
                }
            }
        }
        for reader in self.readers.drain(..) {
            reader.abort();
        }
        Ok(())
    }

    fn mark_ready(&mut self, at: u64) -> ReadyInfo {
        self.ready_at_ms = Some(at);
        self.ready_info(at)
    }

    fn ready_info(&self, at: u64) -> ReadyInfo {
        ReadyInfo {
            pid: self.pid,
            version: self.version.clone(),
            ready_at_ms: at,
        }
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
        let code_text = code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        ErrorBody::new(
            ErrorCode::CoreExitedEarly,
            format!(
                "Core exited before listening on {} (exit code {code_text})",
                self.socks_addr
            ),
        )
        .with_detail(serde_json::json!({
            "exit_code": code,
            "pid": self.pid,
            "socks_addr": self.socks_addr.to_string(),
            "recent_output": self.recent_tail(),
        }))
    }

    fn not_ready_error(&self, deadline: Duration, pending: &[SocketAddr]) -> ErrorBody {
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
            "socks_addr": self.socks_addr.to_string(),
            "pid": self.pid,
            "recent_output": self.recent_tail(),
        }))
    }
}

enum WaitOutcome {
    Ready(u64),
    Exited(Option<i32>),
    NotReady,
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

/// Try each remaining listener once. Return true when no addresses remain pending.
/// Remove successful addresses. Subsequent core output events trigger checks only of the remaining
/// listeners.
async fn probe_all(pending: &mut Vec<SocketAddr>) -> bool {
    let mut still = Vec::with_capacity(pending.len());
    for addr in pending.drain(..) {
        if !addr_is_connectable(addr).await {
            still.push(addr);
        }
    }
    *pending = still;
    pending.is_empty()
}

/// Attempt one local connection in response to core output or exit.
async fn addr_is_connectable(addr: SocketAddr) -> bool {
    matches!(
        tokio::time::timeout(
            CONNECT_ATTEMPT_DEADLINE,
            tokio::net::TcpStream::connect(addr)
        )
        .await,
        Ok(Ok(_))
    )
}

fn spawn_reader<R>(
    reader: R,
    stream: &'static str,
    logs: broadcast::Sender<LogLine>,
    ticks: mpsc::UnboundedSender<()>,
    recent: Arc<Mutex<VecDeque<String>>>,
    level: LogLevel,
) -> tokio::task::JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        while let Ok(Some(text)) = lines.next_line().await {
            if let Ok(mut recent) = recent.lock() {
                if recent.len() == RECENT_LINES {
                    recent.pop_front();
                }
                recent.push_back(text.clone());
            }
            let line = parse_log_line(&text, stream);
            // Wake readiness waiters before forwarding output to subscribers.
            let _ = ticks.send(());
            forward_to_tracing(&line, level);
            let _ = logs.send(line);
        }
        // One stream's EOF does not imply process exit. recv() yields None only after both tick
        // senders have been dropped.
    })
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

/// Read the first line of xray version or return an error if none was observed.
async fn read_version(xray_bin: &Path) -> Result<String, ErrorBody> {
    let probe = Command::new(xray_bin)
        .arg("version")
        .stdin(Stdio::null())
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
    let output = output.map_err(|e| {
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("Could not run {} version: {e}", xray_bin.display()),
        )
    })?;
    if !output.status.success() {
        return Err(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!(
                "{} version returned exit code {:?}",
                xray_bin.display(),
                output.status.code()
            ),
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if first.is_empty() {
        return Err(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("{} version produced no output", xray_bin.display()),
        ));
    }
    Ok(first.to_string())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
        .max(1)
}

/// Clear FD_CLOEXEC so exec preserves the descriptor number in the child.
/// Fail before spawn if the flag cannot be cleared. A later TUN device error would obscure the
/// actual cause. This function changes flags only; the caller retains ownership and controls the
/// descriptor lifetime.
fn clear_cloexec(fd: i32) -> Result<(), ErrorBody> {
    if fd < 0 {
        return Err(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("Invalid utun descriptor: {fd}"),
        ));
    }
    // SAFETY: F_GETFD and F_SETFD operate on flags and use no pointers. The caller owns the
    // descriptor and keeps it valid across spawn.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 {
            return Err(ErrorBody::new(
                ErrorCode::DatapathUnavailable,
                format!(
                    "Could not read flags for descriptor {fd}: {}",
                    std::io::Error::last_os_error()
                ),
            ));
        }
        if libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
            return Err(ErrorBody::new(
                ErrorCode::DatapathUnavailable,
                format!(
                    "Could not clear FD_CLOEXEC on descriptor {fd}: {}",
                    std::io::Error::last_os_error()
                ),
            ));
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
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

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
        let dir = std::env::temp_dir().join(format!(
            "tp-datapath-{tag}-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn spec(bin: PathBuf, config: PathBuf, socks: SocketAddr) -> DatapathSpec {
        DatapathSpec {
            xray_bin: bin,
            config_path: config,
            socks_addr: socks,
            required_addrs: Vec::new(),
            log_level: LogLevel::Info,
            tun_fd: None,
        }
    }

    /// Readiness requires every mandatory listener to accept a connection.
    /// Regression test: the API can open later than SOCKS. Announcing Connected too soon can cause
    /// the stats connection to fail for the lifetime of a session.
    #[tokio::test]
    async fn ready_requires_every_required_addr_to_accept() {
        let dir = temp_dir("multi");
        // Use a real listener for the ready SOCKS port.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                if listener.accept().await.is_err() {
                    break;
                }
            }
        });
        // Port 1 has no listener, so the second address is still pending.
        let not_yet: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let (bin, _serial) = fake_core(
            &dir,
            "fake-xray-multi",
            "echo 'svc up'\nexec tail -f /dev/null",
        );
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();

        let mut dp = start(&DatapathSpec {
            xray_bin: bin,
            config_path: cfg,
            socks_addr: socks,
            required_addrs: vec![not_yet],
            log_level: LogLevel::Info,
            tun_fd: None,
        })
        .await
        .unwrap();

        let err = dp
            .wait_ready_within(Duration::from_millis(300))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::DatapathUnavailable, "{err:?}");
        let detail = err.detail.expect("expected error detail");
        assert!(
            detail["pending_addrs"]
                .as_str()
                .unwrap_or("")
                .contains("127.0.0.1:1"),
            "unready address must appear in detail: {detail}"
        );
        dp.stop().await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Positive control: both required listeners accept connections.
    #[tokio::test]
    async fn ready_when_all_required_addrs_accept() {
        let dir = temp_dir("multi-ok");
        let socks_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks = socks_listener.local_addr().unwrap();
        let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = api_listener.local_addr().unwrap();
        for listener in [socks_listener, api_listener] {
            tokio::spawn(async move {
                loop {
                    if listener.accept().await.is_err() {
                        break;
                    }
                }
            });
        }
        let (bin, _serial) = fake_core(
            &dir,
            "fake-xray-multi-ok",
            "echo 'svc up'\nexec tail -f /dev/null",
        );
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();

        let mut dp = start(&DatapathSpec {
            xray_bin: bin,
            config_path: cfg,
            socks_addr: socks,
            required_addrs: vec![api],
            log_level: LogLevel::Info,
            tun_fd: None,
        })
        .await
        .unwrap();
        let info = dp.wait_ready_within(Duration::from_secs(5)).await.unwrap();
        assert!(info.ready_at_ms > 1_700_000_000_000);
        dp.stop().await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One output line from the core triggers an actual TCP connection. Readiness does not depend
    /// on matching log text.
    #[tokio::test]
    async fn ready_when_the_socks_port_accepts_a_connection() {
        let dir = temp_dir("ready");
        // Use a real listener to represent the ready SOCKS port.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                if listener.accept().await.is_err() {
                    break;
                }
            }
        });
        let (bin, _serial) = fake_core(
            &dir,
            "fake-xray",
            "echo 'fake core started'\nexec tail -f /dev/null",
        );
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();

        let mut dp = start(&spec(bin, cfg, addr)).await.unwrap();
        assert!(dp.pid().is_some());
        assert_eq!(
            dp.ready_at_ms(),
            None,
            "readiness timestamp must be None before readiness"
        );

        let info = dp.wait_ready_within(Duration::from_secs(5)).await.unwrap();
        assert!(
            info.ready_at_ms > 1_700_000_000_000,
            "readiness timestamp must come from the clock"
        );
        assert_eq!(dp.ready_at_ms(), Some(info.ready_at_ms));
        // The fixture returns a version string from its version subcommand just as a real Xray
        // binary does.
        assert!(
            info.version.starts_with("fake-xray"),
            "actual: {}",
            info.version
        );

        dp.stop().await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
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
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();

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
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A live core that never listens reports DatapathUnavailable at the deadline.
    #[tokio::test]
    async fn alive_but_not_listening_times_out_as_unavailable() {
        let dir = temp_dir("quiet");
        let (bin, _serial) = fake_core(&dir, "fake-xray-quiet", "exec tail -f /dev/null");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, "{}").unwrap();
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();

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
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();

        let dp = start(&spec(bin, cfg, addr)).await.unwrap();
        let pid = dp.pid().unwrap();
        assert!(process_alive(pid), "new child must be alive");

        dp.stop().await.unwrap();
        assert!(!process_alive(pid), "child must be gone after stop()");
        let _ = std::fs::remove_dir_all(&dir);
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
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();

        let dp = start(&spec(bin, cfg, addr)).await.unwrap();
        let pid = dp.pid().unwrap();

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

    /// Use a real pipe and fcntl to verify FD_CLOEXEC is cleared so the descriptor can reach the
    /// core.
    #[test]
    fn clear_cloexec_makes_a_real_fd_inheritable() {
        let mut fds = [0i32; 2];
        // SAFETY: pipe(2) writes two descriptors into the supplied array.
        assert_eq!(
            unsafe { libc::pipe(fds.as_mut_ptr()) },
            0,
            "could not create pipe"
        );

        // Set CLOEXEC as the daemon does on receipt. SAFETY: only read and write flags on fds[0].
        unsafe {
            let flags = libc::fcntl(fds[0], libc::F_GETFD);
            assert!(flags >= 0);
            assert_eq!(
                libc::fcntl(fds[0], libc::F_SETFD, flags | libc::FD_CLOEXEC),
                0
            );
        }

        clear_cloexec(fds[0]).expect("clear CLOEXEC");

        // SAFETY: read flags on fds[0], then close both owned descriptors.
        unsafe {
            let flags = libc::fcntl(fds[0], libc::F_GETFD);
            assert!(flags >= 0);
            assert_eq!(
                flags & libc::FD_CLOEXEC,
                0,
                "FD_CLOEXEC must be clear for inheritance"
            );
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    #[test]
    fn clear_cloexec_rejects_an_invalid_fd() {
        assert!(clear_cloexec(-1).is_err());
        // An unlikely-to-be-open descriptor must produce an error.
        assert!(clear_cloexec(1_000_000).is_err());
    }
}
