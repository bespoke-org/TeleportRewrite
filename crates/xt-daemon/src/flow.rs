//! Datapath operations: connect, disconnect, switch nodes, and probe.
//! Translate actual events into state-machine signals. Writing the configuration yields
//! ConfigReady, a running process yields CoreStarted with its PID, and a listening SOCKS port
//! yields CoreReady with its timestamp. A failure or exit yields CoreExited with the cause and
//! transitions to Disconnected. Do not retry or silently select another node.

use std::net::SocketAddr;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use xt_contract::error::{internal, ErrorBody, ErrorCode};
use xt_contract::model::{
    LogLevel, LogLine, NodeId, NoticeSeverity, ProbeResult, RunMode, Stage,
};
use xt_contract::protocol::Event;
use xt_datapath::{DatapathSpec, RunningDatapath};
use xt_probe::{ProbePlan, ProbeTarget, Prober};
use xt_state::{apply, begin_connect, begin_switch, Signal};
use xt_stats::StatsClient;
use xt_helperproto::{SessionRef, TunUpArgs};

use crate::helper::HelperClient;

use crate::{
    api_addr_for, now_ms, parse_loopback_addr, Shared, CORE_STOP_DEADLINE, PROBE_BASE_PORT,
};

/// Connect specifies a mode. Switch retains the current session mode. See
/// [`switch_needs_tun_flow`].
#[derive(Clone, Copy, Debug)]
pub(crate) enum Intent {
    Connect(RunMode),
    Switch,
}

/// Maximum wait for the statistics service at startup.
/// After TCP becomes ready, give the gRPC service a short window to respond. If it cannot, leave
/// SOCKS usable and report the counters as unavailable.
const STATS_WARMUP_DEADLINE: Duration = Duration::from_secs(5);

/// A core session needs a stop-request channel and an exit-notification channel.
/// The supervisor sends one exit notification for both requested stops and unexpected exits.
/// Disconnect waits for that notification.
pub(crate) struct CoreSession {
    stop_tx: tokio::sync::mpsc::Sender<()>,
    exit_rx: Option<tokio::sync::oneshot::Receiver<CoreExit>>,
}

/// Distinguish a requested stop from a crash.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CoreExit {
    Stopped,
    Died(Option<i32>),
}

/// Keep the helper connection and session reference for tun_down.
pub(crate) struct TunSession {
    pub helper: HelperClient,
    pub session: SessionRef,
}

/// Default TUN parameters until settings expose them.
const TUN_ADDRESS: &str = "198.18.0.1/15";
const TUN_GATEWAY: &str = "198.18.0.1";
const TUN_MTU: u16 = 1420;
const TUN_DNS_SERVER: &str = "198.18.0.2";
const TUN_DEFAULT_ROUTES: &[&str] = &["0.0.0.0/1", "128.0.0.0/1"];
/// AF_UNIX socket shared with helperd's default --socket.
const HELPER_SOCKET: &str = "/var/run/xraytun-helper.sock";

struct PreparedConfig {
    socks_addr: SocketAddr,
    api_addr: SocketAddr,
    config_path: PathBuf,
}

/// Determine whether a node switch must use the TUN flow.
/// begin_switch preserves the session mode. A TUN session waits for RoutesCommitted, which SOCKS
/// never emits. Running the proxy flow here would leave the old routes in place and the session
/// stuck in CommittingRoutes. Disconnect the old TUN session before connecting the replacement.
/// This pure predicate can be tested independently.
pub(crate) fn switch_needs_tun_flow(state: &xt_state::State) -> bool {
    // Use matches! to satisfy the match_like_matches_macro lint in CI.
    matches!(
        state,
        xt_state::State::Connected { mode: RunMode::Tun, .. }
            | xt_state::State::Connecting { mode: RunMode::Tun, .. }
            | xt_state::State::Disconnecting { mode: RunMode::Tun, .. }
    )
}

impl Shared {
    /// Connect to a node, including reconnecting after a switch.
    pub(crate) async fn connect_flow(self: &Arc<Self>, node_id: NodeId, intent: Intent) {
        if matches!(intent, Intent::Connect(RunMode::Tun)) {
            self.connect_tun_flow(node_id).await;
            return;
        }
        // TUN switches stop Xray and restore routes and DNS before connecting the replacement.
        // Observers see Disconnected, Connecting, then Connected.
        if matches!(intent, Intent::Switch) && switch_needs_tun_flow(&self.snapshot_state().await) {
            self.disconnect_flow().await;
            self.connect_tun_flow(node_id).await;
            return;
        }
        // This SOCKS path supports CI's real-Xray loopback test and headless debugging. The
        // 2026-10-16 product decision limits the UI and CLI to TUN. Never expose SOCKS as a
        // successful TUN connection.
        let _op = self.op_lock.lock().await;
        // Measure startup latency from this instant.
        let connect_started_ms = now_ms();

        // Submit the intent to the state machine.
        let state = self.snapshot_state().await;
        let transition = match intent {
            Intent::Connect(mode) => begin_connect(&state, mode, node_id.clone()),
            // Selecting a node while disconnected starts a connection.
            Intent::Switch => match state.stage() {
                Stage::Disconnected => begin_connect(&state, RunMode::Proxy, node_id.clone()),
                _ => begin_switch(&state, node_id.clone()),
            },
        };
        let transition = match transition {
            Ok(transition) => transition,
            Err(error) => {
                self.emit_intent_error(error).await;
                return;
            }
        };
        self.log_daemon(LogLevel::Info, format!("Connecting to node {node_id}")).await;
        // Discard the previous core's counters and version until the new instance produces a
        // sample.
        self.clear_stats().await;
        self.set_datapath_version(None).await;
        self.commit(transition).await; // Connecting{PreparingConfig}

        // Stop the previous core before reusing its SOCKS port.
        self.stop_core_session().await;

        // PreparingConfig: generate, write, and validate the configuration.
        let prepared = match self.prepare_config(&node_id).await {
            Ok(prepared) => prepared,
            Err(error) => {
                self.fail_connect(error).await;
                return;
            }
        };

        let state = self.snapshot_state().await;
        let transition = match apply(&state, Signal::ConfigReady, now_ms()) {
            Ok(transition) => transition,
            Err(error) => {
                self.fail_connect(error).await;
                return;
            }
        };
        self.commit(transition).await; // Connecting{StartingCore}

        // StartingCore: launch the process.
        let spec = DatapathSpec {
            xray_bin: self.config.xray_bin.clone(),
            config_path: prepared.config_path.clone(),
            socks_addr: prepared.socks_addr,
            // Require both API and SOCKS listeners to accept connections before connecting the
            // stats client.
            required_addrs: vec![prepared.api_addr],
            log_level: self.settings_view().await.log_level,
            tun_fd: None,
        };
        let mut datapath = match xt_datapath::start(&spec).await {
            Ok(datapath) => datapath,
            Err(error) => {
                self.fail_connect(error).await;
                return;
            }
        };
        let pid = match datapath.pid() {
            Some(pid) => pid,
            None => {
                // Fail if no PID is available. Zero would misrepresent the process.
                let _ = datapath.stop().await;
                self.fail_connect(internal("Core started but its PID is unavailable")).await;
                return;
            }
        };
        self.set_datapath_version(datapath.version()).await;
        self.log_daemon(LogLevel::Info, format!("Core started with PID {pid}")).await;

        let state = self.snapshot_state().await;
        match apply(&state, Signal::CoreStarted { pid }, now_ms()) {
            Ok(transition) => self.commit(transition).await, // AwaitingReady
            Err(error) => {
                let _ = datapath.stop().await;
                self.fail_connect(error).await;
                return;
            }
        }

        // AwaitingReady: each output line triggers a SOCKS connection check.
        let ready = match datapath.wait_ready().await {
            Ok(info) => info,
            Err(error) => {
                // Reap the core before reporting a startup failure.
                let _ = datapath.stop().await;
                self.fail_connect(error).await;
                return;
            }
        };

        // Install the stats client before publishing Connected.
        // Clients can request Status as soon as Connected arrives. Verify the service returned a
        // real counter sample. An h2 handshake only shows the API listener accepted a connection.
        // Wait for the next core log line before each subsequent check. The check itself produces
        // output. At the deadline, publish a notice and leave statistics unavailable.
        let mut ticks = datapath.logs();
        let warmup_deadline = tokio::time::Instant::now() + STATS_WARMUP_DEADLINE;
        let mut stats_ready = false;
        loop {
            match StatsClient::connect(prepared.api_addr).await {
                Ok(client) => match client.sample().await {
                    Ok(_) => {
                        // Do not cache the pre-traffic warm-up sample. Its zero counters could mask
                        // the first Status sample after Connected.
                        self.set_stats_client(Some(Arc::new(client))).await;
                        stats_ready = true;
                    }
                    Err(error) => {
                        tracing::debug!(error = %error, "StatsService has not responded yet. Waiting for the next core log entry.");
                    }
                },
                Err(error) => {
                    tracing::debug!(error = %error, "API listener has not established an h2 session. Waiting for the next core log entry.");
                }
            }
            if stats_ready || tokio::time::Instant::now() >= warmup_deadline {
                break;
            }
            // Wake on actual core output. The deadline bounds a silent core as in xt-datapath's
            // wait_ready.
            match tokio::time::timeout_at(warmup_deadline, ticks.recv()).await {
                Ok(Ok(_)) => {}
                // Missing intermediate log lines is harmless. Wait for the next line.
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
                // End the wait on closed output streams or timeout.
                Ok(Err(_)) | Err(_) => break,
            }
        }
        if !stats_ready {
            self.emit_notice(
                NoticeSeverity::Warning,
                ErrorCode::DatapathUnavailable,
                "Statistics service timed out during startup. Traffic statistics are unavailable.".to_string(),
            )
            .await;
        }

        let state = self.snapshot_state().await;
        match apply(&state, Signal::CoreReady { at_ms: ready.ready_at_ms }, now_ms()) {
            Ok(transition) => self.commit(transition).await, // Connected
            Err(error) => {
                let _ = datapath.stop().await;
                self.fail_connect(error).await;
                return;
            }
        }

        // Supervise the core so an unexpected exit triggers a transition.
        let (stop_tx, stop_rx) = tokio::sync::mpsc::channel(1);
        let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(supervise(Arc::clone(self), datapath, stop_rx, exit_tx));
        self.install_core(CoreSession { stop_tx, exit_rx: Some(exit_rx) }).await;
        self.publish_view().await;
        self.log_daemon(
            LogLevel::Info,
            format!(
                "Connected to {node_id} (PID {pid}, ready in {}ms)",
                ready.ready_at_ms.saturating_sub(connect_started_ms)
            ),
        )
        .await;
    }

    /// Report failed startup as Disconnected with last_error.
    async fn fail_connect(&self, error: ErrorBody) {
        let state = self.snapshot_state().await;
        match apply(&state, Signal::CoreExited { error: error.clone() }, now_ms()) {
            Ok(transition) => self.commit(transition).await,
            // If a concurrent disconnect already finished, publish the actual state.
            Err(_) => self.publish_view().await,
        }
        self.emit_notice(NoticeSeverity::Error, error.code, error.message).await;
    }

    /// Generate and write the configuration before running xray run -test.
    async fn prepare_config(&self, node_id: &NodeId) -> Result<PreparedConfig, ErrorBody> {
        let settings = self.settings_view().await;
        let socks_addr = parse_loopback_addr(&settings.socks_listen, "SOCKS listen address")?;
        let api_addr = api_addr_for(socks_addr)?;
        let selected = self.outbound_spec(node_id).await?;

        let inputs = xt_xrayconf::ConfigInputs {
            listen_socks: socks_addr,
            api_listen: api_addr,
            selected,
            log_level: settings.log_level,
        };
        // xt-xrayconf generates the configuration. The daemon writes and validates it.
        let json = xt_xrayconf::generate(&inputs)?;
        let config_path = self.config.active_config_path();
        if let Some(dir) = config_path.parent() {
            tokio::fs::create_dir_all(dir).await.map_err(|e| {
                ErrorBody::new(ErrorCode::Io, format!("Could not create configuration directory: {e}"))
            })?;
        }
        tokio::fs::write(&config_path, json.as_bytes()).await.map_err(|e| {
            ErrorBody::new(
                ErrorCode::Io,
                format!("Could not write configuration {}: {e}", config_path.display()),
            )
        })?;

        // Validate before spawning to report config_invalid instead of an unexpected process exit.
        xt_datapath::validate_config(&self.config.xray_bin, &config_path).await?;
        Ok(PreparedConfig { socks_addr, api_addr, config_path })
    }

    /// TUN connect: discover the uplink, prepare the configuration, acquire the descriptor from the
    /// helper, start Xray, check readiness, then commit routes.
    /// Since T2 (2026-10-01), TUN requests can reach this path. Real-Mac acceptance for helper
    /// installation and rollback, utun, routes and DNS remains pending. Discover the uplink before
    /// generating the configuration: Xray needs its name for autoOutboundsInterface and
    /// sockopt.interface. Fail discovery rather than assume en0.
    async fn connect_tun_flow(self: &Arc<Self>, node_id: NodeId) {
        let _op = self.op_lock.lock().await;
        let connect_started_ms = now_ms();

        let state = self.snapshot_state().await;
        let transition = match begin_connect(&state, RunMode::Tun, node_id.clone()) {
            Ok(t) => t,
            Err(e) => return self.emit_intent_error(e).await,
        };
        self.log_daemon(LogLevel::Info, format!("Connecting to node {node_id} (TUN)")).await;
        self.clear_stats().await;
        self.set_datapath_version(None).await;
        self.commit(transition).await; // Connecting{PreparingConfig}
        self.stop_core_session().await;

        // PreparingConfig: generate the TUN configuration.
        let settings = self.settings_view().await;
        let api_addr = match parse_loopback_addr(&settings.socks_listen, "API address") {
            Ok(socks) => match api_addr_for(socks) {
                Ok(a) => a,
                Err(e) => return self.fail_connect(e).await,
            },
            Err(e) => return self.fail_connect(e).await,
        };
        let selected = match self.outbound_spec(&node_id).await {
            Ok(s) => s,
            Err(e) => return self.fail_connect(e).await,
        };
        // Connect to the helper and discover the physical uplink before generating the
        // configuration.
        let helper = match HelperClient::connect(std::path::Path::new(HELPER_SOCKET)).await {
            Ok(h) => h,
            Err(e) => return self.fail_connect(e).await,
        };
        let (physical_interface, physical_gateway) = match helper.discover_physical().await {
            Ok(uplink) => uplink,
            // Assuming en0 might route direct traffic through the wrong interface.
            Err(e) => return self.fail_connect(e).await,
        };
        self.log_daemon(
            LogLevel::Info,
            match physical_gateway {
                Some(gateway) => format!("Physical uplink: {physical_interface} (gateway {gateway})"),
                None => format!("Physical uplink: {physical_interface} (no gateway entry, using interface route)"),
            },
        )
        .await;
        let json = match xt_xrayconf::generate_tun(&xt_xrayconf::TunConfigInputs {
            api_listen: api_addr,
            selected,
            log_level: settings.log_level,
            addresses: vec![TUN_ADDRESS.to_string()],
            gateway: TUN_GATEWAY.to_string(),
            mtu: TUN_MTU,
            dns_server_addr: TUN_DNS_SERVER.to_string(),
            physical_interface,
        }) {
            Ok(j) => j,
            Err(e) => return self.fail_connect(e).await,
        };
        let config_path = self.config.active_config_path();
        if let Some(dir) = config_path.parent() {
            if let Err(e) = tokio::fs::create_dir_all(dir).await {
                return self
                    .fail_connect(ErrorBody::new(ErrorCode::Io, format!("Could not create configuration directory: {e}")))
                    .await;
            }
        }
        if let Err(e) = tokio::fs::write(&config_path, json.as_bytes()).await {
            return self
                .fail_connect(ErrorBody::new(ErrorCode::Io, format!("Could not write configuration: {e}")))
                .await;
        }
        // Skip static preflight for TUN. Upstream main/run.go starts Xray before checking -test, so
        // preflight tries to create a real utun. On macOS that requires root or XRAY_TUN_FD, which
        // arrives after TunUp. A preflight failure here would incorrectly label the configuration
        // invalid.
        // A real Mac reported the misleading error "interface name must be utunN" on 2026-10-16.
        // Let the running core report actual configuration errors through xt_datapath.
        let state = self.snapshot_state().await;
        match apply(&state, Signal::ConfigReady, now_ms()) {
            Ok(t) => self.commit(t).await, // StartingCore
            Err(e) => return self.fail_connect(e).await,
        }

        // Reuse the discovery connection for TunUp and TakeTunFd.
        let session = match helper
            .tun_up(TunUpArgs {
                addresses: vec![TUN_ADDRESS.to_string()],
                mtu: TUN_MTU,
                bypass_routes: vec![],
                default_routes: TUN_DEFAULT_ROUTES.iter().map(|s| s.to_string()).collect(),
                dns_servers: vec![TUN_DNS_SERVER.to_string()],
            })
            .await
        {
            Ok(s) => s,
            Err(e) => return self.fail_connect(e).await,
        };
        let tun_fd = match helper.take_tun_fd(&session).await {
            Ok(fd) => fd,
            Err(e) => {
                let _ = helper.tun_down(&session).await;
                return self.fail_connect(e).await;
            }
        };

        // StartingCore: launch Xray with XRAY_TUN_FD.
        let spec = DatapathSpec {
            xray_bin: self.config.xray_bin.clone(),
            config_path: config_path.clone(),
            // TUN has no SOCKS listener. Check only the API listener.
            socks_addr: api_addr,
            required_addrs: vec![],
            log_level: settings.log_level,
            tun_fd: Some(tun_fd),
        };
        let spawn_result = xt_datapath::start(&spec).await;
        // After exec the core owns an inherited descriptor. Close the parent's copy so it cannot
        // leak or keep the interface alive after tun_down.
        // SAFETY: the helper passed this unowned descriptor via SCM_RIGHTS. OwnedFd closes this
        // copy exactly once. A successfully spawned child already has its own copy.
        let _daemon_fd_copy = unsafe { OwnedFd::from_raw_fd(tun_fd) };
        let mut datapath = match spawn_result {
            Ok(d) => d,
            Err(e) => {
                let _ = helper.tun_down(&session).await;
                return self.fail_connect(e).await;
            }
        };
        let pid = match datapath.pid() {
            Some(pid) => pid,
            None => {
                let _ = datapath.stop().await;
                let _ = helper.tun_down(&session).await;
                return self.fail_connect(internal("Core started but its PID is unavailable")).await;
            }
        };
        self.set_datapath_version(datapath.version()).await;
        let state = self.snapshot_state().await;
        match apply(&state, Signal::CoreStarted { pid }, now_ms()) {
            Ok(t) => self.commit(t).await, // AwaitingReady
            Err(e) => {
                let _ = datapath.stop().await;
                let _ = helper.tun_down(&session).await;
                return self.fail_connect(e).await;
            }
        }

        // AwaitingReady: wait for the API listener.
        let ready = match datapath.wait_ready().await {
            Ok(info) => info,
            Err(e) => {
                let _ = datapath.stop().await;
                let _ = helper.tun_down(&session).await;
                return self.fail_connect(e).await;
            }
        };
        let state = self.snapshot_state().await;
        match apply(&state, Signal::CoreReady { at_ms: ready.ready_at_ms }, now_ms()) {
            Ok(t) => self.commit(t).await, // CommittingRoutes
            Err(e) => {
                let _ = datapath.stop().await;
                let _ = helper.tun_down(&session).await;
                return self.fail_connect(e).await;
            }
        }

        // ---- CommittingRoutes: helper.CommitRoutes → RoutesCommitted ---------
        if let Err(e) = helper.commit_routes(&session).await {
            let _ = datapath.stop().await;
            let _ = helper.tun_down(&session).await;
            return self.fail_connect(e).await;
        }
        let state = self.snapshot_state().await;
        match apply(&state, Signal::RoutesCommitted, now_ms()) {
            Ok(t) => self.commit(t).await, // Connected
            Err(e) => {
                let _ = datapath.stop().await;
                let _ = helper.tun_down(&session).await;
                return self.fail_connect(e).await;
            }
        }

        // Start supervision and retain the TUN session for tun_down.
        let (stop_tx, stop_rx) = tokio::sync::mpsc::channel(1);
        let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(supervise(Arc::clone(self), datapath, stop_rx, exit_tx));
        self.install_core(CoreSession { stop_tx, exit_rx: Some(exit_rx) }).await;
        *self.tun.lock().await = Some(TunSession { helper, session });
        self.publish_view().await;
        self.log_daemon(
            LogLevel::Info,
            format!(
                "Connected to {node_id} (TUN, ready in {}ms)",
                ready.ready_at_ms.saturating_sub(connect_started_ms)
            ),
        )
        .await;
    }

    /// Stop the core and transition to Disconnected. Clear last_error and retain log history.
    pub(crate) async fn disconnect_flow(self: &Arc<Self>) {
        let _op = self.op_lock.lock().await;
        let state = self.snapshot_state().await;
        match state.stage() {
            // The intent is already satisfied. Publish the current terminal view so the caller can
            // finish.
            Stage::Disconnected | Stage::Disconnecting => {
                self.publish_view().await;
                return;
            }
            _ => {}
        }

        let transition = match apply(&state, Signal::Disconnected, now_ms()) {
            Ok(transition) => transition,
            Err(error) => {
                self.emit_intent_error(error).await;
                return;
            }
        };
        self.log_daemon(LogLevel::Info, "Disconnecting").await;
        self.commit(transition).await; // Disconnecting
        self.stop_core_session().await;
        // Stop the datapath first, then restore routes and DNS through the helper (architecture
        // section 4.2).
        if let Some(tun) = self.tun.lock().await.take() {
            let _ = tun.helper.tun_down(&tun.session).await;
        }

        let state = self.snapshot_state().await;
        if state.stage() == Stage::Disconnecting {
            match apply(&state, Signal::Disconnected, now_ms()) {
                // A normal stop clears last_error.
                Ok(transition) => self.commit(transition).await,
                Err(error) => self.emit_intent_error(error).await,
            }
        } else {
            // Preserve any unexpected exit already reported by the supervisor.
            self.publish_view().await;
        }
        self.log_daemon(LogLevel::Info, "Disconnected").await;
    }

    /// Request a stop and wait for confirmation. Calling this without an active session does
    /// nothing.
    pub(crate) async fn stop_core_session(&self) {
        let session = self.take_core().await;
        if let Some(mut session) = session {
            let _ = session.stop_tx.send(()).await;
            if let Some(exit_rx) = session.exit_rx.take() {
                match tokio::time::timeout(CORE_STOP_DEADLINE, exit_rx).await {
                    Ok(_) => {}
                    Err(_) => {
                        // If the supervisor misses the deadline, the process may still be running.
                        // kill_on_drop provides cleanup when the session is dropped.
                        tracing::warn!("Core stop was not confirmed before the deadline. The process may still be running.");
                    }
                }
            }
        }
        self.clear_stats().await;
        self.set_datapath_version(None).await;
    }

    /// An unexpected core exit ends the session in failure without restarting it.
    pub(crate) async fn on_core_died(self: &Arc<Self>, code: Option<i32>) {
        let _op = self.op_lock.lock().await;
        let state = self.snapshot_state().await;
        match state.stage() {
            // Let disconnect finish its own transition from Disconnecting to Disconnected.
            Stage::Disconnected | Stage::Disconnecting => return,
            _ => {}
        }

        let code_text = code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".to_string());
        let error = ErrorBody::new(
            ErrorCode::CoreExitedEarly,
            format!("Datapath process exited unexpectedly (exit code {code_text})"),
        )
        .with_detail(serde_json::json!({ "exit_code": code }));
        match apply(&state, Signal::CoreExited { error: error.clone() }, now_ms()) {
            Ok(transition) => self.commit(transition).await,
            Err(_) => self.publish_view().await,
        }
        // Clear the handle so a subsequent stop cannot wait for an exit that already happened.
        let _ = self.take_core().await;
        self.clear_stats().await;
        self.set_datapath_version(None).await;
        self.emit_notice(NoticeSeverity::Error, error.code, error.message).await;
    }

    /// Measure TTFB sequentially through an auxiliary core with a SOCKS listener per node.
    pub(crate) async fn probe_flow(self: &Arc<Self>, node_ids: Vec<NodeId>) {
        let _probe = self.probe_lock.lock().await;

        let mut specs = Vec::new();
        for id in &node_ids {
            match self.outbound_spec(id).await {
                Ok(spec) => specs.push(spec),
                // Report a missing node individually and continue with the rest of the batch.
                Err(error) => self.publish_probe_failure(id.clone(), error).await,
            }
        }
        if specs.is_empty() {
            return;
        }

        let (config_json, ports) = match xt_xrayconf::generate_probe(&specs, PROBE_BASE_PORT) {
            Ok(built) => built,
            Err(error) => {
                for spec in &specs {
                    self.publish_probe_failure(spec.node_id.clone(), error.clone()).await;
                }
                return;
            }
        };
        let prober = match Prober::new(&self.config.probe_url) {
            Ok(prober) => prober,
            Err(error) => {
                for spec in &specs {
                    self.publish_probe_failure(spec.node_id.clone(), error.clone()).await;
                }
                return;
            }
        };
        let targets = specs
            .iter()
            .zip(ports.iter())
            .map(|(spec, port)| ProbeTarget {
                node_id: spec.node_id.clone(),
                socks_addr: SocketAddr::from(([127, 0, 0, 1], *port)),
            })
            .collect();
        let plan = ProbePlan {
            xray_bin: self.config.xray_bin.clone(),
            config_json,
            config_path: self.config.probe_config_path(),
            targets,
        };

        match prober.run(&plan).await {
            Ok(results) => {
                for result in results {
                    self.publish_event(Event::Probe { result });
                }
            }
            Err(error) => {
                // Report an auxiliary core startup or configuration failure for each node.
                for spec in &specs {
                    self.publish_probe_failure(spec.node_id.clone(), error.clone()).await;
                }
            }
        }
    }

    async fn publish_probe_failure(&self, node_id: NodeId, error: ErrorBody) {
        let result = ProbeResult::failed(node_id, error, now_ms());
        self.publish_event(Event::Probe { result });
        // A probe failure does not change the session. Log it and send its cause in the Probe
        // event.
        self.log_daemon(LogLevel::Warn, "Node probe failed (see the Probe event for the cause)").await;
    }
}

/// Wait for an exit or stop request for this session.
/// Prefer the process-exit branch when the process dies concurrently with a stop request so a crash
/// remains visible.
async fn supervise(
    shared: Arc<Shared>,
    mut datapath: RunningDatapath,
    mut stop_rx: tokio::sync::mpsc::Receiver<()>,
    exit_tx: tokio::sync::oneshot::Sender<CoreExit>,
) {
    let logs = tokio::spawn(pump_logs(Arc::clone(&shared), datapath.logs()));
    let outcome = tokio::select! {
        biased;
        code = datapath.wait_exit() => CoreExit::Died(code),
        _ = stop_rx.recv() => {
            let _ = datapath.stop().await;
            CoreExit::Stopped
        }
    };
    logs.abort();
    // Notify the disconnect operation before handling the state transition.
    let _ = exit_tx.send(outcome);
    if let CoreExit::Died(code) = outcome {
        shared.on_core_died(code).await;
    }
}

/// Forward core stdout and stderr to the ring buffer and event bus.
async fn pump_logs(
    shared: Arc<Shared>,
    mut rx: tokio::sync::broadcast::Receiver<LogLine>,
) {
    loop {
        match rx.recv().await {
            Ok(line) => shared.push_log(line).await,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                // The subscriber lagged behind the core. Record the number of missed lines.
                tracing::warn!(skipped, "Core log subscriber lagged behind. Some lines were omitted from the buffer.");
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xt_state::State;

    fn node() -> NodeId {
        NodeId::new("node-1")
    }

    fn connecting(mode: RunMode) -> State {
        State::Connecting {
            phase: xt_contract::model::ConnectPhase::AwaitingReady,
            mode,
            node_id: node(),
            pid: Some(1),
            ready_at_ms: Some(1),
        }
    }

    /// Cover every branch so the reported mode matches the datapath.
    #[test]
    fn only_tun_sessions_route_a_switch_through_the_tun_flow() {
        assert!(switch_needs_tun_flow(&State::Connected {
            mode: RunMode::Tun,
            node_id: node(),
            pid: 1,
            ready_at_ms: 1,
            connected_since_ms: 2,
        }));
        assert!(switch_needs_tun_flow(&connecting(RunMode::Tun)));
        assert!(switch_needs_tun_flow(&State::Disconnecting {
            mode: RunMode::Tun,
            node_id: node(),
            pid: Some(1),
        }));

        // Proxy sessions use the proxy flow.
        assert!(!switch_needs_tun_flow(&State::Connected {
            mode: RunMode::Proxy,
            node_id: node(),
            pid: 1,
            ready_at_ms: 1,
            connected_since_ms: 2,
        }));
        assert!(!switch_needs_tun_flow(&connecting(RunMode::Proxy)));
        // While idle, begin_switch reports a conflict. Do not change flows here.
        assert!(!switch_needs_tun_flow(&State::Disconnected { last_error: None }));
    }
}
