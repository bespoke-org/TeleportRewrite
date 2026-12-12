//! Datapath operations: connect, disconnect, switch nodes, and probe.
//! Translate actual events into state-machine signals. Writing the configuration yields
//! ConfigReady, a running process yields CoreStarted with its PID, and a listening SOCKS port
//! yields CoreReady with its timestamp. A failure or exit yields CoreExited with the cause and
//! transitions to Disconnected. Connection attempts never silently retry or select another node.

use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tp_contract::error::{internal, ErrorBody, ErrorCode};
use tp_contract::model::{LogLevel, LogLine, NodeId, NoticeSeverity, ProbeResult, RunMode, Stage};
use tp_contract::protocol::Event;
use tp_datapath::{DatapathSpec, ReadyInfo, RunningDatapath};
use tp_helperproto::{SessionRef, TunUpArgs};
use tp_probe::{ProbePlan, ProbeTarget, Prober};
use tp_state::{apply, begin_connect, begin_switch, Signal, State};
use tp_stats::StatsClient;
use tp_xrayconf::OutboundSpec;

use crate::helper::HelperClient;

use crate::{
    api_addr_for, now_ms, parse_loopback_addr, Shared, CORE_STOP_DEADLINE, PROBE_BASE_PORT,
};

/// Connect specifies a mode. Switch requires an existing session and retains its mode.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Intent {
    Connect(RunMode),
    Switch,
}

impl Intent {
    pub(super) fn transition(
        self,
        state: &tp_state::State,
        node: &NodeId,
    ) -> Result<tp_state::Transition, ErrorBody> {
        match self {
            Self::Connect(mode) => begin_connect(state, mode, node.clone()),
            Self::Switch => begin_switch(state, node.clone()),
        }
    }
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
    exit_rx: tokio::sync::oneshot::Receiver<CoreExit>,
}

/// Distinguish a requested stop from a crash.
#[derive(Clone, Copy, Debug)]
pub(crate) enum CoreExit {
    Stopped,
    Died(Option<i32>),
}

/// Default TUN parameters until settings expose them.
const TUN_ADDRESS: &str = "198.18.0.1/15";
const TUN_GATEWAY: &str = "198.18.0.1";
const TUN_MTU: u16 = 1420;
// DNS packets follow the TUN route to the selected node. The destination must be a real resolver.
// TODO: Support split DNS by routing tunnel DNS queries to Xray so it can select a resolver per domain.
const TUN_DNS_SERVER: &str = "1.1.1.1";
const TUN_DEFAULT_ROUTES: &[&str] = &["0.0.0.0/1", "128.0.0.0/1"];
struct PreparedConfig {
    socks_addr: SocketAddr,
    api_addr: SocketAddr,
    config_path: PathBuf,
    xray_bin: PathBuf,
}

/// Keep the outer proxy connection on the uplink when the two IPv4 half-default routes move to utun.
/// Resolve before changing DNS or routes. IPv6 traffic is outside those routes already.
async fn proxy_host_routes(endpoint: &str) -> Result<Vec<String>, ErrorBody> {
    let addresses = tokio::net::lookup_host(endpoint).await.map_err(|error| {
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("Could not resolve the proxy endpoint: {error}"),
        )
    })?;
    let mut routes = Vec::new();
    for address in addresses {
        if let std::net::IpAddr::V4(ip) = address.ip() {
            if !ip.is_loopback() && !ip.is_link_local() {
                routes.push(format!("{ip}/32"));
            }
        }
    }
    routes.sort_unstable();
    routes.dedup();
    Ok(routes)
}

impl Shared {
    /// Connect to a node, including reconnecting after a switch.
    pub(crate) async fn connect_flow(self: &Arc<Self>, node_id: NodeId, intent: Intent) {
        let Ok(_session) = self.session_gate.acquire().await else {
            return;
        };
        if matches!(intent, Intent::Connect(RunMode::Tun)) {
            self.connect_tun_flow(node_id).await;
            return;
        }
        let state = self.snapshot_state().await;
        if matches!(intent, Intent::Switch)
            && matches!(
                state,
                State::Connected {
                    mode: RunMode::Tun,
                    ..
                }
            )
        {
            if let Err(error) = self.disconnect(None).await {
                return self.emit_intent_error(error).await;
            }
            return self.connect_tun_flow(node_id).await;
        }
        // This SOCKS path supports CI's real-Xray loopback test and headless debugging. The
        // 2026-10-16 product decision limits the UI and CLI to TUN. Never expose SOCKS as a
        // successful TUN connection.
        // Measure startup latency from this instant.
        let connect_started_ms = now_ms();

        // Submit the intent to the state machine.
        let transition = match intent.transition(&state, &node_id) {
            Ok(transition) => transition,
            Err(error) => {
                self.emit_intent_error(error).await;
                return;
            }
        };
        self.log_daemon(LogLevel::Info, format!("Connecting to node {node_id}"))
            .await;
        // Discard the previous core's counters and version until the new instance produces a
        // sample.
        self.clear_stats().await;
        self.set_datapath_version(None).await;
        self.commit(transition).await; // Connecting{PreparingConfig}

        if let Err(error) = self.stop_session().await {
            return self.report_core_failure(error).await;
        }

        // PreparingConfig: generate, write, and validate the configuration.
        let prepared = match self.prepare_config(&node_id).await {
            Ok(prepared) => prepared,
            Err(error) => {
                self.report_core_failure(error).await;
                return;
            }
        };

        if let Err(error) = self.advance(Signal::ConfigReady).await {
            return self.report_core_failure(error).await;
        }

        // StartingCore: launch the process.
        let spec = DatapathSpec {
            xray_bin: prepared.xray_bin,
            config_path: prepared.config_path,
            socks_addr: prepared.socks_addr,
            // Require both API and SOCKS listeners to accept connections before connecting the
            // stats client.
            required_addrs: vec![prepared.api_addr],
            log_level: self.settings_view().await.log_level,
            tun_fd: None,
        };
        let mut datapath = match tp_datapath::start(&spec).await {
            Ok(datapath) => datapath,
            Err(error) => {
                self.report_core_failure(error).await;
                return;
            }
        };
        let pid = match datapath.pid() {
            Some(pid) => pid,
            None => {
                // Fail if no PID is available. Zero would misrepresent the process.
                let _ = datapath.stop().await;
                self.report_core_failure(internal("Core started but its PID is unavailable"))
                    .await;
                return;
            }
        };
        self.set_datapath_version(datapath.version()).await;
        self.log_daemon(LogLevel::Info, format!("Core started with PID {pid}"))
            .await;

        if let Err(error) = self.advance(Signal::CoreStarted { pid }).await {
            let _ = datapath.stop().await;
            return self.report_core_failure(error).await;
        }

        // AwaitingReady: each output line triggers a SOCKS connection check.
        let ready = match datapath.wait_ready().await {
            Ok(info) => info,
            Err(error) => {
                // Reap the core before reporting a startup failure.
                let _ = datapath.stop().await;
                self.report_core_failure(error).await;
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
            // Wake on actual core output. The deadline bounds a silent core as in tp-datapath's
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
                "Statistics service timed out during startup. Traffic statistics are unavailable."
                    .to_string(),
            )
            .await;
        }

        if let Err(error) = self
            .advance(Signal::CoreReady {
                at_ms: ready.ready_at_ms,
            })
            .await
        {
            let _ = datapath.stop().await;
            return self.report_core_failure(error).await;
        }

        // Supervise the core so an unexpected exit triggers a transition.
        self.supervise_core(datapath).await;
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

    async fn supervise_core(self: &Arc<Self>, datapath: RunningDatapath) {
        let (stop_tx, stop_rx) = tokio::sync::mpsc::channel(1);
        let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(supervise(Arc::clone(self), datapath, stop_rx, exit_tx));
        *self.core.lock().await = Some(CoreSession { stop_tx, exit_rx });
    }

    /// Report a startup failure or an unexpected exit as Disconnected with last_error.
    async fn report_core_failure(&self, error: ErrorBody) {
        let state = self.snapshot_state().await;
        match apply(
            &state,
            Signal::CoreExited {
                error: error.clone(),
            },
            now_ms(),
        ) {
            Ok(transition) => self.commit(transition).await,
            // If a concurrent disconnect already finished, publish the actual state.
            Err(_) => self.publish_view().await,
        }
        self.emit_notice(NoticeSeverity::Error, error.code, error.message)
            .await;
    }

    /// Generate and write the configuration before running xray run -test.
    async fn prepare_config(&self, node_id: &NodeId) -> Result<PreparedConfig, ErrorBody> {
        let settings = self.settings_view().await;
        let socks_addr = parse_loopback_addr(&settings.socks_listen, "SOCKS listen address")?;
        let api_addr = api_addr_for(socks_addr)?;
        let selected = self.outbound_spec(node_id).await?;
        let xray_bin = self.config.resolve_xray_bin()?;

        let inputs = tp_xrayconf::ConfigInputs {
            listen_socks: socks_addr,
            api_listen: api_addr,
            selected,
            log_level: settings.log_level,
        };
        // tp-xrayconf generates the configuration. The daemon writes and validates it.
        let json = tp_xrayconf::generate(&inputs)?;
        let config_path = self.config.write_xray_config(&json).await?;

        // Validate before spawning to report config_invalid instead of an unexpected process exit.
        tp_datapath::validate_config(&xray_bin, &config_path).await?;
        Ok(PreparedConfig {
            socks_addr,
            api_addr,
            config_path,
            xray_bin,
        })
    }

    /// Discover the physical uplink, start Xray, then let the helper commit routes.
    async fn connect_tun_flow(self: &Arc<Self>, node_id: NodeId) {
        let started = now_ms();
        let state = self.snapshot_state().await;
        let transition = match begin_connect(&state, RunMode::Tun, node_id.clone()) {
            Ok(transition) => transition,
            Err(error) => return self.emit_intent_error(error).await,
        };
        self.log_daemon(
            LogLevel::Info,
            format!("Connecting to node {node_id} (TUN)"),
        )
        .await;
        self.commit(transition).await;

        // A previous core may have exited without releasing its TUN. Finish its cleanup first.
        if let Err(error) = self.stop_session().await {
            return self.report_core_failure(error).await;
        }
        match self.start_tun(&node_id).await {
            Ok((datapath, ready)) => {
                self.supervise_core(datapath).await;
                self.publish_view().await;
                self.log_daemon(
                    LogLevel::Info,
                    format!(
                        "Connected to {node_id} (TUN, ready in {}ms)",
                        ready.ready_at_ms.saturating_sub(started)
                    ),
                )
                .await;
            }
            Err(error) => {
                if let Err(cleanup) = self.tun.release().await {
                    self.log_daemon(LogLevel::Error, format!("TUN cleanup pending: {cleanup}"))
                        .await;
                }
                self.report_core_failure(error).await;
            }
        }
    }

    async fn start_tun(&self, node: &NodeId) -> Result<(RunningDatapath, ReadyInfo), ErrorBody> {
        let settings = self.settings_view().await;
        let api_addr = api_addr_for(parse_loopback_addr(&settings.socks_listen, "API address")?)?;
        let xray_bin = self.config.resolve_xray_bin()?;
        let (selected, endpoint) = {
            let catalog = self.catalog.lock().await;
            let node = catalog.get(node).ok_or_else(|| {
                ErrorBody::new(
                    ErrorCode::NotFound,
                    "The selected destination is no longer in the catalog",
                )
            })?;
            (
                OutboundSpec {
                    node_id: node.id.clone(),
                    outbound: node.outbound.clone(),
                },
                node.endpoint.clone(),
            )
        };
        let bypass_routes = proxy_host_routes(&endpoint).await?;
        let mut helper = HelperClient::connect_for_tun(&self.tun.socket).await?;
        let (physical_interface, gateway) = helper.discover_physical().await?;
        let uplink = match gateway {
            Some(gateway) => format!("Physical uplink: {physical_interface} (gateway {gateway})"),
            None => format!(
                "Physical uplink: {physical_interface} (no gateway entry, using interface route)"
            ),
        };
        self.log_daemon(LogLevel::Info, uplink).await;

        let config = tp_xrayconf::generate_tun(&tp_xrayconf::TunConfigInputs {
            api_listen: api_addr,
            selected,
            log_level: settings.log_level,
            addresses: vec![TUN_ADDRESS.to_string()],
            gateway: TUN_GATEWAY.to_string(),
            mtu: TUN_MTU,
            dns_server_addr: TUN_DNS_SERVER.to_string(),
            physical_interface,
        })?;
        let config_path = self.config.write_xray_config(&config).await?;
        // Xray's static preflight opens a utun. Only the running core gets the inherited descriptor.
        self.advance(Signal::ConfigReady).await?;

        let session = helper
            .tun_up(TunUpArgs {
                addresses: vec![TUN_ADDRESS.to_string()],
                mtu: TUN_MTU,
                bypass_routes,
                default_routes: TUN_DEFAULT_ROUTES.iter().map(|s| s.to_string()).collect(),
                dns_servers: vec![TUN_DNS_SERVER.to_string()],
            })
            .await?;
        // The helper releases an unclaimed session if this connection closes.
        self.tun.remember(&session)?;
        let fd = helper.take_tun_fd(&session).await?;
        let mut datapath = tp_datapath::start(&DatapathSpec {
            xray_bin,
            config_path,
            socks_addr: api_addr,
            required_addrs: vec![],
            log_level: settings.log_level,
            tun_fd: Some(fd.as_raw_fd()),
        })
        .await?;
        drop(fd);

        match self
            .commit_tun_routes(&mut datapath, &mut helper, &session)
            .await
        {
            Ok(ready) => Ok((datapath, ready)),
            Err(error) => {
                let _ = datapath.stop().await;
                Err(error)
            }
        }
    }

    async fn commit_tun_routes(
        &self,
        datapath: &mut RunningDatapath,
        helper: &mut HelperClient,
        session: &SessionRef,
    ) -> Result<ReadyInfo, ErrorBody> {
        let pid = datapath
            .pid()
            .ok_or_else(|| internal("Datapath process PID is unavailable"))?;
        self.set_datapath_version(datapath.version()).await;
        self.advance(Signal::CoreStarted { pid }).await?;
        let ready = datapath.wait_ready().await?;
        self.advance(Signal::CoreReady {
            at_ms: ready.ready_at_ms,
        })
        .await?;
        helper.commit_routes(session).await?;
        self.advance(Signal::RoutesCommitted).await?;
        Ok(ready)
    }

    async fn advance(&self, signal: Signal) -> Result<(), ErrorBody> {
        let transition = apply(&self.snapshot_state().await, signal, now_ms())?;
        self.commit(transition).await;
        Ok(())
    }

    pub(crate) async fn disconnect_flow(self: &Arc<Self>) {
        let Ok(_session) = self.session_gate.acquire().await else {
            return;
        };
        if let Err(error) = self.disconnect(None).await {
            self.emit_intent_error(error).await;
        }
    }

    /// The caller holds the session permit through teardown. Publish the cause of a crash after cleanup.
    async fn disconnect(&self, cause: Option<ErrorBody>) -> Result<(), ErrorBody> {
        let stage = self.snapshot_state().await.stage();
        if matches!(stage, Stage::Connected | Stage::Connecting) {
            self.log_daemon(LogLevel::Info, "Disconnecting").await;
            self.advance(Signal::Disconnected).await?;
        }
        self.stop_core_session().await;
        // A helper restart can lose the teardown reply. Keep the session until cleanup is confirmed.
        let mut shutdown = self.shutting_down.subscribe();
        let mut delay = Duration::from_secs(1);
        while let Err(error) = self.tun.release().await {
            self.log_daemon(LogLevel::Warn, format!("TUN cleanup pending: {error}"))
                .await;
            if tokio::time::timeout(delay, shutdown.wait_for(|&stopping| stopping))
                .await
                .is_ok()
            {
                return Err(error);
            }
            delay = (delay * 2).min(Duration::from_secs(30));
        }
        if let Some(error) = cause {
            self.report_core_failure(error).await;
        } else if stage == Stage::Disconnected {
            self.publish_view().await; // Preserve a previously reported core error.
        } else {
            self.advance(Signal::Disconnected).await?;
            self.log_daemon(LogLevel::Info, "Disconnected").await;
        }
        Ok(())
    }

    /// Xray releases its descriptor before the helper restores routes and DNS.
    pub(crate) async fn stop_session(&self) -> Result<(), ErrorBody> {
        self.stop_core_session().await;
        self.tun.release().await
    }

    /// Request a stop and wait for confirmation. Calling this without an active session does
    /// nothing.
    pub(crate) async fn stop_core_session(&self) {
        if let Some(session) = self.take_core().await {
            let _ = session.stop_tx.send(()).await;
            if tokio::time::timeout(CORE_STOP_DEADLINE, session.exit_rx)
                .await
                .is_err()
            {
                tracing::warn!("Core stop was not confirmed before the deadline. The process may still be running.");
            }
        }
        self.clear_stats().await;
        self.set_datapath_version(None).await;
    }

    /// Restore networking before reporting the exit of the current core.
    pub(crate) async fn on_core_died(
        &self,
        code: Option<i32>,
        stop_rx: &tokio::sync::mpsc::Receiver<()>,
    ) {
        let Ok(_session) = self.session_gate.acquire().await else {
            return;
        };
        // A switch or disconnect drops this core's stop sender before releasing the permit.
        if stop_rx.is_closed() {
            return;
        }

        let code_text = code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let error = ErrorBody::new(
            ErrorCode::CoreExitedEarly,
            format!("Datapath process exited unexpectedly (exit code {code_text})"),
        )
        .with_detail(serde_json::json!({ "exit_code": code, "reason": "connection_interrupted" }));
        if let Err(error) = self.disconnect(Some(error)).await {
            self.log_daemon(LogLevel::Error, format!("TUN cleanup pending: {error}"))
                .await;
        }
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

        match self.probe_batch(&specs).await {
            Ok(results) => {
                for result in results {
                    self.publish_event(Event::Probe { result });
                }
            }
            Err(error) => {
                // Report an auxiliary core startup or configuration failure for each node.
                for spec in specs {
                    self.publish_probe_failure(spec.node_id, error.clone())
                        .await;
                }
            }
        }
    }

    /// Run one temporary Xray for all nodes. A setup error applies to the whole batch.
    async fn probe_batch(&self, specs: &[OutboundSpec]) -> Result<Vec<ProbeResult>, ErrorBody> {
        let (config_json, ports) = tp_xrayconf::generate_probe(specs, PROBE_BASE_PORT)?;
        let prober = Prober::new(&self.config.probe_url)?;
        let targets = specs
            .iter()
            .zip(ports)
            .map(|(spec, port)| ProbeTarget {
                node_id: spec.node_id.clone(),
                socks_addr: SocketAddr::from(([127, 0, 0, 1], port)),
            })
            .collect();
        let plan = ProbePlan {
            xray_bin: self.config.resolve_xray_bin()?,
            config_json,
            working_dir: self.config.state_dir.clone(),
            targets,
        };
        prober.run(&plan).await
    }

    async fn publish_probe_failure(&self, node_id: NodeId, error: ErrorBody) {
        let result = ProbeResult::failed(node_id, error, now_ms());
        self.publish_event(Event::Probe { result });
        // A probe failure does not change the session. Log it and send its cause in the Probe
        // event.
        self.log_daemon(
            LogLevel::Warn,
            "Node probe failed (see the Probe event for the cause)",
        )
        .await;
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
        shared.on_core_died(code, &stop_rx).await;
    }
}

/// Forward core stdout and stderr to the ring buffer and event bus.
async fn pump_logs(shared: Arc<Shared>, mut rx: tokio::sync::broadcast::Receiver<LogLine>) {
    loop {
        match rx.recv().await {
            Ok(line) => shared.push_log(line).await,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                // The subscriber lagged behind the core. Record the number of missed lines.
                tracing::warn!(
                    skipped,
                    "Core log subscriber lagged behind. Some lines were omitted from the buffer."
                );
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
}
