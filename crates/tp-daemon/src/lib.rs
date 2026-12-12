//! The control-plane daemon assembles the domain crates and serves clients over IPC.
//!
//! # Why the daemon runs in its own process
//!
//! A UI crash or reload leaves the tunnel running. The CLI and the Swift app use the same
//! local socket protocol (docs/ipc.md).
//!
//! # Responsibilities
//!
//! `tp-state` handles state transitions, `tp-nodes` owns the node catalog, `tp-xrayconf` generates
//! configuration, `tp-datapath` manages the core process, and `tp-stats` supplies the byte counts.
//! The daemon wires these crates together, translates observed events into state transitions and
//! publishes the results to subscribers.
//!
//! # Event-driven operation
//!
//! * State machine signals advance a connection when the configuration reaches disk, the process
//!   starts, the SOCKS listener accepts a connection, or the process exits.
//! * Listener retries run only during startup. Shutdown and individual samples have deadlines.
//! * A `Status` request triggers sampling. Requests within 100 ms reuse the last sample, so idle
//!   clients need no timer.

pub mod flow;
mod helper;
mod subs;

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tokio::sync::Mutex;
use tp_bus::{Bus, EventStream};
use tp_contract::error::{bad_request, not_found, ErrorBody, ErrorCode};
use tp_contract::model::{
    Capability, ConnectionView, DaemonHello, LogLevel, LogLine, NodeId, NodeSource, NodeView,
    Notice, NoticeSeverity, SettingsPatch, SettingsView, StatsView, SubscriptionId,
    SubscriptionView,
};
use tp_contract::protocol::{Event, Frame, Outcome, Request, Response};
use tp_ipc::{Connection, Server};
use tp_nodes::Catalog;
use tp_settings::Settings;
use tp_state::State;
use tp_stats::StatsClient;

/// Capacity of the recent log ring returned by TailLogs. Empty history returns no lines.
const LOG_RING_CAPACITY: usize = 500;

/// Reuse a successful sample for requests within 100 ms. Idle clients do not trigger sampling.
const STATS_GATE: Duration = Duration::from_millis(100);

/// Maximum time to stop the core through tp-datapath.
pub(crate) const CORE_STOP_DEADLINE: Duration = Duration::from_secs(8);

/// Base SOCKS port for probes. Each node gets the next port.
pub(crate) const PROBE_BASE_PORT: u16 = 21000;

/// Inputs needed to start a daemon instance.
#[derive(Clone, Debug)]
pub struct DaemonConfig {
    pub socket_path: PathBuf,
    pub state_dir: PathBuf,
    /// Xray executable name or path, resolved when a probe or connection needs it.
    pub xray_bin: PathBuf,
    /// Initial value only when settings.json does not exist. Existing settings take precedence.
    pub log_level: LogLevel,
    /// Local subscription body (base64, URI list or Clash YAML).
    pub subscription_file: PathBuf,
    /// Probe destination. Tests can replace the public target with a loopback address.
    pub probe_url: String,
}

impl DaemonConfig {
    /// Resolve Xray in the daemon's environment before a child switches to its asset directory.
    fn resolve_xray_bin(&self) -> Result<PathBuf, ErrorBody> {
        resolve_xray_in(
            &self.xray_bin,
            Path::new("."),
            std::env::var_os("PATH").as_deref(),
        )
    }

    pub fn settings_path(&self) -> PathBuf {
        self.state_dir.join("settings.json")
    }
    pub fn active_config_path(&self) -> PathBuf {
        self.state_dir.join("xray.json")
    }
    // TODO: Write xray.json and imported-nodes.json atomically with mode 0600 in a private state directory.
    async fn write_xray_config(&self, json: &str) -> Result<PathBuf, ErrorBody> {
        let path = self.active_config_path();
        tokio::fs::create_dir_all(&self.state_dir)
            .await
            .map_err(|e| file_error(&self.state_dir, e))?;
        tokio::fs::write(&path, json)
            .await
            .map_err(|e| file_error(&path, e))?;
        Ok(path)
    }

    /// File for manually imported nodes from Request::ImportNodes.
    /// Keep manual imports separate from subscription records so a bad source does not affect the
    /// other. The catalog distinguishes NodeSource::Subscription from NodeSource::Manual.
    pub fn imported_nodes_path(&self) -> PathBuf {
        self.state_dir.join("imported-nodes.json")
    }
    /// Subscription state contains full URL tokens. write_json writes it with mode 0600.
    pub fn subscriptions_path(&self) -> PathBuf {
        self.state_dir.join("subscriptions.json")
    }
}

fn resolve_xray_in(
    binary: &Path,
    cwd: &Path,
    search_path: Option<&OsStr>,
) -> Result<PathBuf, ErrorBody> {
    // macOS searches these system directories when PATH is unset. An empty PATH searches cwd.
    let directories = search_path.unwrap_or_else(|| OsStr::new("/usr/bin:/bin"));
    let executable = which::which_in(binary, Some(directories), cwd).map_err(|e| {
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("Cannot locate executable {}: {e}", binary.display()),
        )
    })?;
    if executable.is_absolute() {
        return Ok(executable);
    }
    let daemon_dir = std::env::current_dir().map_err(|e| {
        ErrorBody::new(
            ErrorCode::Io,
            format!("Cannot read daemon working directory: {e}"),
        )
    })?;
    Ok(daemon_dir.join(executable))
}

/// Daemon handle.
pub struct Daemon {
    shared: Arc<Shared>,
}

/// Process-wide observations. Only timestamped statistics and recent log lines are cached.
pub(crate) struct Shared {
    _state_dir_lock: File,
    pub(crate) config: DaemonConfig,
    bus: Bus,
    state: Mutex<State>,
    catalog: Mutex<Catalog>,
    settings: Mutex<Settings>,
    logs: Mutex<VecDeque<LogLine>>,
    core: Mutex<Option<flow::CoreSession>>,
    tun: helper::TunCleanup,
    stats: Mutex<Option<Arc<StatsClient>>>,
    /// Last successful sample and its timestamp, or None before any successful sample.
    stats_gate: Mutex<Option<(StatsView, Instant)>>,
    datapath_version: Mutex<Option<String>>,
    /// One connection change at a time. Shutdown closes the gate while holding the final permit.
    session_gate: tokio::sync::Semaphore,
    /// Wake disconnect recovery so shutdown can take the gate and make its final cleanup attempt.
    shutting_down: tokio::sync::watch::Sender<bool>,
    /// Serialize probes separately because they use their own temporary core.
    probe_lock: Mutex<()>,
    subscriptions: Mutex<Vec<subs::SubscriptionRecord>>,
    started_at_ms: u64,
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
        .max(1)
}

fn notice_level(severity: NoticeSeverity) -> LogLevel {
    match severity {
        NoticeSeverity::Info => LogLevel::Info,
        NoticeSeverity::Warning => LogLevel::Warn,
        NoticeSeverity::Error => LogLevel::Error,
    }
}

impl Shared {
    // State accessors.

    pub(crate) async fn snapshot_state(&self) -> State {
        self.state.lock().await.clone()
    }

    pub(crate) async fn settings_view(&self) -> SettingsView {
        self.settings.lock().await.view()
    }

    pub(crate) async fn list_nodes(&self) -> Vec<NodeView> {
        self.catalog.lock().await.list()
    }

    pub(crate) async fn outbound_spec(
        &self,
        id: &NodeId,
    ) -> Result<tp_xrayconf::OutboundSpec, ErrorBody> {
        self.catalog.lock().await.outbound_spec(id)
    }

    // Logging.

    pub(crate) async fn push_log(&self, line: LogLine) {
        {
            let mut logs = self.logs.lock().await;
            if logs.len() == LOG_RING_CAPACITY {
                logs.pop_front();
            }
            logs.push_back(line.clone());
        }
        self.bus.publish(Event::Log { line });
    }

    pub(crate) async fn log_daemon(&self, level: LogLevel, message: impl Into<String>) {
        self.push_log(LogLine {
            ts_ms: now_ms(),
            level,
            target: "tp-daemon".to_string(),
            message: message.into(),
        })
        .await;
    }

    pub(crate) async fn emit_notice(
        &self,
        severity: NoticeSeverity,
        code: ErrorCode,
        message: impl Into<String>,
    ) {
        let message = message.into();
        let at_ms = now_ms();
        // Publish user notices to the log as well so TailLogs can explain what happened.
        self.push_log(LogLine {
            ts_ms: at_ms,
            level: notice_level(severity),
            target: "tp-daemon".to_string(),
            message: message.clone(),
        })
        .await;
        self.bus.publish(Event::Notice {
            notice: Notice {
                severity,
                code,
                message,
                at_ms,
            },
        });
    }

    // Views.

    async fn datapath_version(&self) -> Option<String> {
        self.datapath_version.lock().await.clone()
    }

    /// Build a view from the last successful sample without collecting a new one.
    /// StatsView includes sampled_at_ms. Return None until a successful sample so the UI can
    /// distinguish missing data from zero.
    pub(crate) async fn publish_view(&self) {
        let stats = self.stats_gate.lock().await.as_ref().map(|(v, _)| *v);
        self.publish_view_with(stats).await;
    }

    pub(crate) async fn publish_view_with(&self, stats: Option<StatsView>) {
        let state = self.snapshot_state().await;
        let mut view = tp_state::to_view(&state, stats, None);
        // Populate the core version from the daemon's observation. The state machine does not own
        // process metadata.
        view.datapath.version = self.datapath_version().await;
        self.bus.set_connection(view.clone());
        self.bus.publish(Event::State { view });
    }

    /// Update the state and publish it immediately.
    /// The flow owns the core session and decides when to await its exit. Do not execute
    /// Action::StopCore here as a second shutdown path.
    pub(crate) async fn commit(&self, transition: tp_state::Transition) {
        *self.state.lock().await = transition.state;
        self.publish_view().await;
    }

    /// An accepted intent may become invalid before execution if a concurrent operation changes
    /// state. It still needs a terminal event.
    pub(crate) async fn emit_intent_error(&self, error: ErrorBody) {
        self.emit_notice(NoticeSeverity::Error, error.code, error.message.clone())
            .await;
        self.publish_view().await;
    }

    // Statistics.

    /// Clear statistics on stop or before starting another session.
    pub(crate) async fn clear_stats(&self) {
        *self.stats.lock().await = None;
        *self.stats_gate.lock().await = None;
    }

    // Flow observation setters.
    // Populate these values only when the core has actually spawned or a sample succeeded.

    pub(crate) async fn set_datapath_version(&self, version: Option<String>) {
        *self.datapath_version.lock().await = version;
    }

    pub(crate) async fn set_stats_client(&self, client: Option<Arc<StatsClient>>) {
        *self.stats.lock().await = client;
    }

    pub(crate) async fn take_core(&self) -> Option<flow::CoreSession> {
        self.core.lock().await.take()
    }

    pub(crate) fn publish_event(&self, event: Event) {
        self.bus.publish(event);
    }

    /// Status requests trigger sampling and share the last result within 100 ms.
    /// The stats client requires both SOCKS and API listeners to accept connections (see
    /// tp-datapath required_addrs). A sampling failure returns None.
    pub(crate) async fn sample_stats(&self) -> Option<StatsView> {
        let client = self.stats.lock().await.clone();
        let client = client?;
        {
            let gate = self.stats_gate.lock().await;
            if let Some((view, at)) = gate.as_ref() {
                if at.elapsed() < STATS_GATE {
                    return Some(*view);
                }
            }
        }
        match client.sample().await {
            Ok(view) => {
                *self.stats_gate.lock().await = Some((view, Instant::now()));
                Some(view)
            }
            Err(error) => {
                // Discard stale counter values if sampling fails.
                tracing::warn!(error = %error, "Could not sample traffic statistics. Reporting them as unavailable.");
                None
            }
        }
    }

    pub(crate) fn hello(&self) -> DaemonHello {
        DaemonHello {
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: tp_contract::PROTOCOL_VERSION,
            // Advertise only implemented capabilities. Clients use this list to decide which
            // actions to show.
            // T2 enabled the TUN entry point on 2026-10-01. Real-Mac acceptance of helper
            // installation and rollback, utun, routes and DNS remains outstanding.
            // SubscriptionFetch uses /usr/bin/curl and has local HTTP end-to-end coverage in
            // tests/e2e_real_xray.rs.
            capabilities: vec![
                // ProxyMode remains available internally for real-Xray SOCKS traffic tests in
                // unprivileged CI. The 2026-10-16 product decision limits UI and CLI connect
                // operations to TUN.
                Capability::ProxyMode,
                Capability::TunMode,
                Capability::Stats,
                Capability::Probe,
                Capability::Subscriptions,
                // Advertise offline manual import so the UI can show its paste action even with an
                // empty catalog.
                Capability::NodeImport,
                // Advertise curl-based remote fetching separately from local NodeImport; they have
                // different network requirements.
                Capability::SubscriptionFetch,
            ],
            pid: std::process::id(),
            started_at_ms: self.started_at_ms,
        }
    }

    async fn status_view(&self) -> ConnectionView {
        let stats = self.sample_stats().await;
        let state = self.snapshot_state().await;
        let mut view = tp_state::to_view(&state, stats, None);
        view.datapath.version = self.datapath_version().await;
        self.bus.set_connection(view.clone());
        self.bus.publish(Event::State { view: view.clone() });
        view
    }

    async fn tail_logs(&self, lines: u32) -> Vec<LogLine> {
        let logs = self.logs.lock().await;
        let want = (lines as usize).min(logs.len());
        logs.iter().skip(logs.len() - want).cloned().collect()
    }

    /// Parse pasted subscriptions or links, merge by node ID, write atomically and replace Manual
    /// entries.
    /// Manual import runs offline. Remote fetching uses add_subscription. Surface parse and I/O
    /// errors rather than treating failures as empty imports.
    async fn import_nodes(&self, payload: String) -> Outcome {
        let parsed = match tp_subs::parse(&payload) {
            Ok(subscription) => subscription,
            Err(error) => return Outcome::error(error),
        };
        // TODO: Serialize concurrent imports through read, merge, save and catalog replacement.
        let path = self.config.imported_nodes_path();
        let (merged, added) = merge_imported(read_imported_nodes(&path).await, parsed.nodes);
        if let Err(error) = save_imported_nodes(&path, &merged).await {
            return Outcome::error(error);
        }
        let total = merged.len();
        let nodes: Vec<tp_subs::ParsedNode> =
            merged.into_iter().map(tp_subs::ParsedNode::from).collect();
        self.catalog
            .lock()
            .await
            .replace_source(NodeSource::Manual, nodes);
        self.log_daemon(
            LogLevel::Info,
            format!("Imported {added} new nodes ({total} manual nodes total)"),
        )
        .await;
        Outcome::ok(Response::Ok)
    }

    /// Validate the URL, download and parse its body, persist, then update the catalog.
    /// Propagate InvalidRequest, Io and parser errors. Never persist an empty record on failure.
    async fn add_subscription(&self, raw_url: String) -> Outcome {
        let url = match subs::validate_url(&raw_url) {
            Ok(url) => url,
            Err(error) => return Outcome::error(error),
        };
        let body = match subs::fetch_body(&url).await {
            Ok(body) => body,
            Err(error) => return Outcome::error(error),
        };
        let parsed = match tp_subs::parse(&body) {
            Ok(parsed) => parsed,
            Err(error) => return Outcome::error(error),
        };
        let node_count = parsed.nodes.len();
        let path = self.config.subscriptions_path();
        {
            let mut records = self.subscriptions.lock().await;
            let id = subs::next_id(records.as_slice());
            let mut next = records.clone();
            next.push(subs::SubscriptionRecord {
                id: id.clone(),
                url: url.clone(),
                fetched_at_ms: Some(now_ms()),
                nodes: parsed.nodes.iter().map(StoredNode::from).collect(),
                last_error: None,
            });
            if let Err(error) = write_json(&path, &next) {
                return Outcome::error(error);
            }
            *records = next;
            drop(records);
            self.catalog.lock().await.replace_source(
                NodeSource::Subscription {
                    id: SubscriptionId::new(id),
                },
                parsed.nodes,
            );
        }
        self.log_daemon(
            LogLevel::Info,
            // Log only the host because subscription URLs can contain access tokens.
            format!(
                "Added subscription {} with {node_count} nodes",
                subs::redact_url(&url)
            ),
        )
        .await;
        Outcome::ok(Response::Ok)
    }

    /// Fetch a subscription again and replace its nodes.
    /// Persist last_error for later inspection and report the failure to the caller immediately.
    async fn refresh_subscription(&self, id: SubscriptionId) -> Outcome {
        if id.as_str() == "local" {
            return Outcome::error(bad_request(
                "Local file subscriptions reload from --subscription-file at startup and cannot be refreshed remotely",
            ));
        }
        // Release the lock after obtaining the URL. A fetch can take 20 seconds and must not block
        // ListSubscriptions.
        let url = {
            let records = self.subscriptions.lock().await;
            match records.iter().find(|record| record.id == id.as_str()) {
                Some(record) => record.url.clone(),
                None => {
                    return Outcome::error(not_found(format!("Subscription {id} does not exist")))
                }
            }
        };
        let path = self.config.subscriptions_path();
        let body = match subs::fetch_body(&url).await {
            Ok(body) => body,
            Err(error) => return self.record_subscription_error(&path, &id, error).await,
        };
        let parsed = match tp_subs::parse(&body) {
            Ok(parsed) => parsed,
            Err(error) => return self.record_subscription_error(&path, &id, error).await,
        };
        let node_count = parsed.nodes.len();
        {
            let mut records = self.subscriptions.lock().await;
            let Some(index) = records.iter().position(|record| record.id == id.as_str()) else {
                return Outcome::error(not_found(format!("Subscription {id} does not exist")));
            };
            // Persist the cloned state before replacing the in-memory copy. If writing fails, the
            // catalog, disk and UI must keep the same previous state. add_subscription and
            // record_subscription_error use this ordering too.
            let mut next = records.clone();
            next[index].nodes = parsed.nodes.iter().map(StoredNode::from).collect();
            next[index].fetched_at_ms = Some(now_ms());
            next[index].last_error = None;
            // save is synchronous, writes a few KiB, and holds no lock across an await point.
            if let Err(error) = write_json(&path, next.as_slice()) {
                return Outcome::error(error);
            }
            *records = next;
        }
        self.catalog
            .lock()
            .await
            .replace_source(NodeSource::Subscription { id: id.clone() }, parsed.nodes);
        self.log_daemon(
            LogLevel::Info,
            format!(
                "Refreshed subscription {} with {node_count} nodes",
                subs::redact_url(&url)
            ),
        )
        .await;
        Outcome::ok(Response::Ok)
    }

    /// Store last_error and return the same error to the caller.
    async fn record_subscription_error(
        &self,
        path: &Path,
        id: &SubscriptionId,
        error: ErrorBody,
    ) -> Outcome {
        {
            let mut records = self.subscriptions.lock().await;
            if let Some(index) = records.iter().position(|record| record.id == id.as_str()) {
                records[index].last_error = Some(error.clone());
                let next = records.clone();
                if let Err(save_error) = write_json(path, &next) {
                    return Outcome::error(save_error);
                }
                *records = next;
            }
        }
        Outcome::error(error)
    }

    // Intent acceptance.

    async fn begin_connect_intent(
        self: &Arc<Self>,
        node_id: NodeId,
        intent: flow::Intent,
    ) -> Outcome {
        let catalog = self.catalog.lock().await;
        if catalog.get(&node_id).is_none() {
            return Outcome::error(not_found(format!(
                "Node {node_id} is not in the current catalog"
            )));
        }
        if let Err(error) = intent.transition(&self.snapshot_state().await, &node_id) {
            return Outcome::error(error);
        }
        let patch = SettingsPatch {
            selected_node: Some(node_id.clone()),
            ..Default::default()
        };
        if let Err(error) = self.patch_settings(&patch).await {
            return Outcome::error(error);
        }
        drop(catalog);

        let shared = Arc::clone(self);
        tokio::spawn(async move { shared.connect_flow(node_id, intent).await });
        Outcome::ok(Response::Accepted)
    }

    fn begin_disconnect_intent(self: &Arc<Self>) -> Outcome {
        let shared = Arc::clone(self);
        tokio::spawn(async move { shared.disconnect_flow().await });
        Outcome::ok(Response::Accepted)
    }

    fn begin_probe_intent(self: &Arc<Self>, node_ids: Vec<NodeId>) -> Outcome {
        let shared = Arc::clone(self);
        tokio::spawn(async move { shared.probe_flow(node_ids).await });
        Outcome::ok(Response::Accepted)
    }

    async fn patch_settings(&self, patch: &SettingsPatch) -> Result<(), ErrorBody> {
        {
            let mut settings = self.settings.lock().await;
            let mut next = settings.clone();
            next.apply_patch(patch);
            tp_settings::save(&self.config.settings_path(), &next)?;
            *settings = next;
        }
        // A saved change cannot alter the running core's listener or log level. Tell the user when
        // it will take effect.
        if (patch.socks_listen.is_some() || patch.log_level.is_some())
            && self.snapshot_state().await.stage() == tp_contract::model::Stage::Connected
        {
            self.emit_notice(
                NoticeSeverity::Info,
                ErrorCode::Conflict,
                "Settings saved. Listener and log level changes take effect on the next connection.",
            )
            .await;
        }
        Ok(())
    }
}

/// Hold this descriptor for the daemon's lifetime so two daemons cannot use the same state.
fn lock_directory(path: &Path) -> Result<File, ErrorBody> {
    fs::create_dir_all(path).map_err(|e| file_error(path, e))?;
    let dir = File::open(path).map_err(|e| file_error(path, e))?;
    // SAFETY: dir owns the descriptor until the lock is released by closing the file.
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(dir);
    }
    let error = io::Error::last_os_error();
    if error.kind() == io::ErrorKind::WouldBlock {
        return Err(tp_contract::error::conflict(format!(
            "Another daemon is using {}",
            path.display()
        )));
    }
    Err(file_error(path, error))
}

impl Daemon {
    /// Recover any owned TUN before accepting requests for this state directory.
    pub async fn bootstrap(config: DaemonConfig) -> Result<Daemon, ErrorBody> {
        Self::bootstrap_with_helper(config, Path::new("/var/run/teleport-helper.sock")).await
    }

    async fn bootstrap_with_helper(
        config: DaemonConfig,
        helper_socket: &Path,
    ) -> Result<Self, ErrorBody> {
        let directory = lock_directory(&config.state_dir)?;
        let tun = helper::TunCleanup::new(&config.state_dir, helper_socket);
        tun.release().await?;

        let settings_path = config.settings_path();
        let mut settings = tp_settings::load(&settings_path)?;
        if !settings_path.exists() {
            // Use the command-line log level on first launch. Existing persistent settings take
            // precedence.
            settings.log_level = config.log_level;
        }

        let mut catalog = Catalog::new();
        let mut subscriptions = subs::load(&config.subscriptions_path()).await;
        // 1. Reconcile the local record with the current --subscription-file. Remove any stale
        // record before reading the file again.
        load_subscription(&config, &mut catalog, &mut subscriptions).await;
        // 2. Load the persisted nodes for each reconciled subscription so startup can work offline.
        // The order matters. Loading nodes first would leave stale local nodes in the catalog if
        // the file is missing or fails to parse, even after the corresponding subscription
        // disappears.
        for record in &subscriptions {
            if record.nodes.is_empty() {
                continue;
            }
            let source = NodeSource::Subscription {
                id: SubscriptionId::new(record.id.clone()),
            };
            let nodes = record
                .nodes
                .iter()
                .cloned()
                .map(tp_subs::ParsedNode::from)
                .collect();
            catalog.replace_source(source, nodes);
        }
        load_imported_nodes_into(&config, &mut catalog).await;

        let shared = Arc::new(Shared {
            _state_dir_lock: directory,
            config,
            bus: Bus::new(256),
            state: Mutex::new(State::disconnected()),
            catalog: Mutex::new(catalog),
            settings: Mutex::new(settings),
            logs: Mutex::new(VecDeque::new()),
            core: Mutex::new(None),
            tun,
            stats: Mutex::new(None),
            stats_gate: Mutex::new(None),
            datapath_version: Mutex::new(None),
            session_gate: tokio::sync::Semaphore::new(1),
            shutting_down: tokio::sync::watch::Sender::new(false),
            probe_lock: Mutex::new(()),
            subscriptions: Mutex::new(subscriptions),
            started_at_ms: now_ms(),
        });

        let node_count = shared.list_nodes().await.len();
        shared
            .log_daemon(
                LogLevel::Info,
                format!("Daemon initialized with {node_count} nodes"),
            )
            .await;
        // Collect messages under the lock, then log after releasing it. log_daemon also acquires
        // locks.
        let broken: Vec<String> = {
            let records = shared.subscriptions.lock().await;
            records
                .iter()
                .filter_map(|record| {
                    record.last_error.as_ref().map(|error| {
                        format!(
                            "Subscription {} has an error: {}",
                            subs::redact_url(&record.url),
                            error.message
                        )
                    })
                })
                .collect()
        };
        for line in broken {
            shared.log_daemon(LogLevel::Error, line).await;
        }
        Ok(Daemon { shared })
    }

    pub fn socket_path(&self) -> &Path {
        &self.shared.config.socket_path
    }

    /// Bind the listener without starting the service loop.
    /// Callers can connect immediately after bind() returns without polling for the socket file.
    pub async fn bind(self) -> Result<BoundDaemon, ErrorBody> {
        let server = Server::bind(&self.shared.config.socket_path).await?;
        self.shared
            .log_daemon(
                LogLevel::Info,
                format!("Listening on {}", server.path().display()),
            )
            .await;
        Ok(BoundDaemon {
            shared: self.shared,
            server,
        })
    }

    /// Bind and serve connections until shutdown.
    pub async fn serve(
        self,
        shutdown: tokio::sync::oneshot::Receiver<()>,
    ) -> Result<(), ErrorBody> {
        self.bind().await?.serve(shutdown).await
    }
}

/// Daemon with a bound socket that has not started accepting clients.
pub struct BoundDaemon {
    shared: Arc<Shared>,
    server: Server,
}

impl BoundDaemon {
    pub fn socket_path(&self) -> &Path {
        self.server.path()
    }

    /// Serve clients until shutdown, then stop any running datapath.
    pub async fn serve(self, shutdown: impl std::future::Future) -> Result<(), ErrorBody> {
        let BoundDaemon { shared, server } = self;
        tokio::pin!(shutdown);
        let mut clients = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = clients.join_next(), if !clients.is_empty() => {}
                accepted = server.accept() => {
                    match accepted {
                        Ok(conn) => {
                            let shared = Arc::clone(&shared);
                            clients.spawn(handle_connection(shared, conn));
                        }
                        Err(error) => {
                            // A single accept error must not terminate the daemon.
                            tracing::warn!(error = %error, "Accept failed");
                        }
                    }
                }
                _ = &mut shutdown => break,
            }
        }
        shared.shutting_down.send_replace(true);
        drop(server);
        clients.shutdown().await;
        // Let an in-flight connection finish installing its core and TUN session before teardown.
        let _session = shared
            .session_gate
            .acquire()
            .await
            .expect("only serve closes the session gate");
        shared.session_gate.close();
        shared.stop_session().await?;
        shared.log_daemon(LogLevel::Info, "Daemon stopped").await;
        Ok(())
    }
}

/// On-disk representation of a manually imported node.
/// ParsedNode is parser output and implements only Serialize. Declare stored fields explicitly so
/// the disk format can evolve independently.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct StoredNode {
    id: String,
    name: String,
    protocol: String,
    endpoint: String,
    outbound: serde_json::Value,
}

impl From<&tp_subs::ParsedNode> for StoredNode {
    fn from(node: &tp_subs::ParsedNode) -> Self {
        Self {
            id: node.id.as_str().to_string(),
            name: node.name.clone(),
            protocol: node.protocol.clone(),
            endpoint: node.endpoint.clone(),
            outbound: node.outbound.clone(),
        }
    }
}

impl From<StoredNode> for tp_subs::ParsedNode {
    fn from(node: StoredNode) -> Self {
        Self {
            id: NodeId::new(node.id),
            name: node.name,
            protocol: node.protocol,
            endpoint: node.endpoint,
            outbound: node.outbound,
        }
    }
}

/// Merge by node ID, keeping the first occurrence, and return the merged list and number of
/// additions. Pure for unit tests.
fn merge_imported(
    existing: Vec<StoredNode>,
    parsed: Vec<tp_subs::ParsedNode>,
) -> (Vec<StoredNode>, usize) {
    let mut seen: std::collections::HashSet<String> =
        existing.iter().map(|node| node.id.clone()).collect();
    let mut merged = existing;
    let mut added = 0usize;
    for node in parsed {
        if seen.insert(node.id.as_str().to_string()) {
            merged.push(StoredNode::from(&node));
            added += 1;
        }
    }
    (merged, added)
}

/// Read manual imports. A missing file is normal on first startup. A corrupt file starts empty and
/// logs an error without preventing startup.
async fn read_imported_nodes(path: &Path) -> Vec<StoredNode> {
    match tokio::fs::read(path).await {
        Ok(bytes) => match serde_json::from_slice::<Vec<StoredNode>>(&bytes) {
            Ok(nodes) => nodes,
            Err(error) => {
                tracing::error!(
                    error = %error,
                    path = %path.display(),
                    "Manual node file is corrupt. Starting with an empty manual list. Importing again will overwrite the file."
                );
                Vec::new()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            tracing::error!(error = %error, path = %path.display(), "Could not read manual node file");
            Vec::new()
        }
    }
}

fn file_error(path: &Path, error: impl std::fmt::Display) -> ErrorBody {
    ErrorBody::new(ErrorCode::Io, format!("{}: {error}", path.display()))
}

/// Replace a private JSON file atomically. The state directory lock serializes daemon processes.
fn write_json(path: &Path, value: &(impl serde::Serialize + ?Sized)) -> Result<(), ErrorBody> {
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| {
        tp_contract::error::internal(format!("Could not encode {}: {e}", path.display()))
    })?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| file_error(&tmp, e))?;
    file.write_all(&bytes).map_err(|e| file_error(&tmp, e))?;
    fs::rename(&tmp, path).map_err(|e| file_error(path, e))
}

/// Write to a temporary file and rename atomically so a crash cannot leave partial JSON.
async fn save_imported_nodes(path: &Path, nodes: &[StoredNode]) -> Result<(), ErrorBody> {
    if let Some(dir) = path.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|error| {
            ErrorBody::new(
                ErrorCode::Io,
                format!(
                    "Could not create state directory {}: {error}",
                    dir.display()
                ),
            )
        })?;
    }
    let body = serde_json::to_vec_pretty(nodes).map_err(|error| {
        ErrorBody::new(
            ErrorCode::Internal,
            format!("Could not serialize imported nodes: {error}"),
        )
    })?;
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, &body).await.map_err(|error| {
        ErrorBody::new(
            ErrorCode::Io,
            format!("Could not write {}: {error}", tmp.display()),
        )
    })?;
    tokio::fs::rename(&tmp, path).await.map_err(|error| {
        ErrorBody::new(
            ErrorCode::Io,
            format!("Could not atomically replace {}: {error}", path.display()),
        )
    })?;
    Ok(())
}

/// Reload manual nodes on startup independently of subscription files.
async fn load_imported_nodes_into(config: &DaemonConfig, catalog: &mut Catalog) {
    let nodes: Vec<tp_subs::ParsedNode> = read_imported_nodes(&config.imported_nodes_path())
        .await
        .into_iter()
        .map(tp_subs::ParsedNode::from)
        .collect();
    if nodes.is_empty() {
        return;
    }
    tracing::info!(count = nodes.len(), "Loaded manually imported nodes");
    catalog.replace_source(NodeSource::Manual, nodes);
}

/// Read the local subscription file into the catalog.
/// On startup replace the previous local record with the current file, respecting edits and
/// deletion. Parse failures allow startup to proceed but appear in last_error and in the log.
async fn load_subscription(
    config: &DaemonConfig,
    catalog: &mut Catalog,
    subscriptions: &mut Vec<subs::SubscriptionRecord>,
) {
    let id = "local".to_string();
    let url = config.subscription_file.display().to_string();
    subscriptions.retain(|record| record.id != id);

    let body = match tokio::fs::read_to_string(&config.subscription_file).await {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            subscriptions.push(subs::SubscriptionRecord {
                id,
                url,
                fetched_at_ms: None,
                nodes: Vec::new(),
                last_error: Some(ErrorBody::new(
                    ErrorCode::Io,
                    format!("Could not read subscription file: {err}"),
                )),
            });
            return;
        }
    };

    match tp_subs::parse(&body) {
        Ok(parsed) => {
            let fetched_at_ms = file_mtime_ms(&config.subscription_file);
            catalog.replace_source(
                NodeSource::Subscription {
                    id: SubscriptionId::new(id.clone()),
                },
                parsed.nodes.clone(),
            );
            subscriptions.push(subs::SubscriptionRecord {
                id,
                url,
                fetched_at_ms,
                nodes: parsed.nodes.iter().map(StoredNode::from).collect(),
                last_error: None,
            });
        }
        Err(error) => {
            subscriptions.push(subs::SubscriptionRecord {
                id,
                url,
                fetched_at_ms: file_mtime_ms(&config.subscription_file),
                nodes: Vec::new(),
                last_error: Some(error),
            });
        }
    }
}

fn file_mtime_ms(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1)
            .max(1),
    )
}

/// Handle incoming requests and forward subscribed events on one connection.
/// Prioritize requests in select so a busy event stream cannot starve client responses.
async fn handle_connection(shared: Arc<Shared>, mut conn: Connection) {
    let mut hellod = false;
    let mut events: Option<EventStream> = None;
    let mut seq: u64 = 0;

    loop {
        tokio::select! {
            biased;
            frame = conn.next_frame() => {
                match frame {
                    Ok(Frame::Request { id, request }) => {
                        let (outcome, close) = dispatch(&shared, &mut hellod, &mut events, request).await;
                        if conn.send(Frame::response(id, outcome)).await.is_err() {
                            break;
                        }
                        if close {
                            break;
                        }
                    }
                    // A response or event from a client violates the frame protocol. Close the
                    // connection.
                    Ok(other) => {
                        tracing::debug!(?other, "Client sent a non-request frame. Closing connection.");
                        break;
                    }
                    Err(error) => {
                        // EOF is normal. Other I/O errors affect this connection only.
                        tracing::debug!(error = %error, "Finished reading connection");
                        break;
                    }
                }
            }
            event = recv_event(&mut events) => {
                match event {
                    Some(event) => {
                        seq += 1;
                        if conn.send(Frame::event(seq, event)).await.is_err() {
                            break;
                        }
                    }
                    // If the bus closes, stop reading requests.
                    None => break,
                }
            }
        }
    }
}

async fn recv_event(events: &mut Option<EventStream>) -> Option<Event> {
    match events {
        Some(stream) => stream.recv().await,
        // Without a subscription this branch remains pending so select only handles requests.
        None => std::future::pending().await,
    }
}

/// Dispatch a request and return its reply and whether to close the connection.
async fn dispatch(
    shared: &Arc<Shared>,
    hellod: &mut bool,
    events: &mut Option<EventStream>,
    request: Request,
) -> (Outcome, bool) {
    if !*hellod {
        // The first request must be hello. Reject version mismatches and close the connection.
        return match request {
            Request::Hello {
                protocol_version, ..
            } => {
                if protocol_version != tp_contract::PROTOCOL_VERSION {
                    (
                        Outcome::error(bad_request(format!(
                            "Protocol version {protocol_version} does not match daemon version {}",
                            tp_contract::PROTOCOL_VERSION
                        ))),
                        true,
                    )
                } else {
                    *hellod = true;
                    (Outcome::ok(Response::Hello(shared.hello())), false)
                }
            }
            _ => (
                Outcome::error(bad_request("First request must be hello")),
                true,
            ),
        };
    }

    match request {
        Request::Hello { .. } => (
            Outcome::error(bad_request("hello may only be sent once")),
            false,
        ),
        Request::Subscribe { topics } => {
            *events = Some(shared.bus.subscribe(&topics));
            (Outcome::ok(Response::Subscribed { topics }), false)
        }
        Request::Status => (
            Outcome::ok(Response::Status(shared.status_view().await)),
            false,
        ),
        Request::ListNodes => (
            Outcome::ok(Response::Nodes {
                nodes: shared.list_nodes().await,
            }),
            false,
        ),
        Request::Connect { node_id, mode } => (
            shared
                .begin_connect_intent(node_id, flow::Intent::Connect(mode))
                .await,
            false,
        ),
        Request::Disconnect => (shared.begin_disconnect_intent(), false),
        Request::SwitchNode { node_id } => (
            shared
                .begin_connect_intent(node_id, flow::Intent::Switch)
                .await,
            false,
        ),
        Request::ProbeNodes { node_ids } => (shared.begin_probe_intent(node_ids), false),
        Request::GetSettings => (
            Outcome::ok(Response::Settings(shared.settings_view().await)),
            false,
        ),
        Request::PatchSettings { patch } => match shared.patch_settings(&patch).await {
            Ok(()) => (Outcome::ok(Response::Ok), false),
            Err(error) => (Outcome::error(error), false),
        },
        Request::ListSubscriptions => {
            let list: Vec<SubscriptionView> = shared
                .subscriptions
                .lock()
                .await
                .iter()
                .map(subs::view)
                .collect();
            (
                Outcome::ok(Response::Subscriptions {
                    subscriptions: list,
                }),
                false,
            )
        }
        // Parse manual imports locally, persist them and replace the Manual catalog source.
        Request::ImportNodes { payload } => (shared.import_nodes(payload).await, false),
        // Fetch remote subscriptions with /usr/bin/curl (see subs).
        Request::AddSubscription { url } => (shared.add_subscription(url).await, false),
        Request::RefreshSubscription { id } => (shared.refresh_subscription(id).await, false),
        Request::TailLogs { lines } => (
            Outcome::ok(Response::Logs {
                logs: shared.tail_logs(lines).await,
            }),
            false,
        ),
    }
}

/// Parse host:port and allow only loopback listeners. This daemon serves local clients.
pub(crate) fn parse_loopback_addr(raw: &str, what: &str) -> Result<SocketAddr, ErrorBody> {
    let addr: SocketAddr = raw
        .trim()
        .parse()
        .map_err(|e| bad_request(format!("Invalid host:port for {what} ({raw}): {e}")))?;
    if !addr.ip().is_loopback() {
        return Err(bad_request(format!(
            "{what} must use a loopback address (got {addr})"
        )));
    }
    Ok(addr)
}

/// Derive the API listener port as SOCKS port + 1 to avoid two ports that can be configured
/// inconsistently.
pub(crate) fn api_addr_for(socks: SocketAddr) -> Result<SocketAddr, ErrorBody> {
    let port = socks
        .port()
        .checked_add(1)
        .ok_or_else(|| bad_request("SOCKS port + 1 overflows. Choose a lower port."))?;
    Ok(SocketAddr::new(socks.ip(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Xray changes directory to load its assets. Resolve executable names and relative paths
    /// in the daemon's directory before launching it.
    #[test]
    fn resolves_xray_from_the_daemons_directory_and_path() {
        let cwd = std::env::temp_dir().join(format!("tp-xray-path-{}", std::process::id()));
        let bin = cwd.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let xray = bin.join("xray");
        let search_path = Some(OsStr::new("bin"));
        let missing = resolve_xray_in(Path::new("xray"), &cwd, search_path).unwrap_err();
        assert_eq!(missing.code, ErrorCode::DatapathUnavailable);

        std::os::unix::fs::symlink("/bin/sh", &xray).unwrap();
        assert_eq!(
            resolve_xray_in(Path::new("xray"), &cwd, search_path).unwrap(),
            xray
        );
        assert_eq!(
            resolve_xray_in(Path::new("bin/xray"), &cwd, None).unwrap(),
            xray
        );

        // An unset PATH uses system directories. An empty PATH searches only the current directory.
        let empty_path = Some(OsStr::new(""));
        assert!(resolve_xray_in(Path::new("sh"), &bin, None)
            .unwrap()
            .is_absolute());
        assert!(resolve_xray_in(Path::new("sh"), &bin, empty_path).is_err());
        assert_eq!(
            resolve_xray_in(Path::new("xray"), &bin, empty_path).unwrap(),
            xray
        );
        std::fs::remove_dir_all(cwd).unwrap();
    }

    fn stored(id: &str) -> StoredNode {
        StoredNode {
            id: id.to_string(),
            name: format!("node-{id}"),
            protocol: "vless".to_string(),
            endpoint: "a.example.com:443".to_string(),
            outbound: serde_json::json!({ "protocol": "vless" }),
        }
    }

    /// Build nodes with the production parser so fixture shapes stay current.
    fn parsed(host: &str) -> tp_subs::ParsedNode {
        let line = format!("vless://uuid-{host}@{host}:443?encryption=none&security=none#{host}");
        tp_subs::parse_links(&line)
            .expect("create test node")
            .remove(0)
    }

    #[test]
    fn merge_imported_keeps_existing_and_dedupes_by_id() {
        let node = parsed("new.example.com");
        let (merged, added) = merge_imported(vec![stored("keep")], vec![node.clone()]);
        assert_eq!(added, 1, "new node must count as an addition");
        assert_eq!(merged.len(), 2, "previous imports must survive");

        // Importing an existing ID again does not duplicate it or count as an addition.
        let (again, added_again) = merge_imported(merged, vec![node.clone()]);
        assert_eq!(
            added_again, 0,
            "repeat import must not count as an addition"
        );
        assert_eq!(again.len(), 2);
        assert!(again.iter().any(|n| n.id == node.id.as_str()));
    }

    #[test]
    fn stored_node_round_trips_through_parsed_node() {
        let node = parsed("roundtrip.example.com");
        let back = tp_subs::ParsedNode::from(StoredNode::from(&node));
        assert_eq!(back.id, node.id);
        assert_eq!(back.name, node.name);
        assert_eq!(back.protocol, node.protocol);
        assert_eq!(back.endpoint, node.endpoint);
        assert_eq!(back.outbound, node.outbound);
    }
}
