//! One task owns the session. Clients submit changes and read the latest published view.
//! A separate shutdown signal can wake the owner even during a teardown retry.

mod check;
mod cleanup;
mod connect;
mod doh;
mod live;
pub(super) use live::RoutingEdit;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep_until, Instant};
use tp_contract::error::{conflict, internal, ErrorBody};
use tp_contract::model::{
    ConnectionView, KillSwitch, NodeId, NoticeSeverity, RunMode, SettingsPatch, Stage, StatsView,
};
use tp_contract::protocol::{Event, PortalTarget};
use tp_state::{apply, begin_connect, begin_switch, Signal, State};
use tp_xray::{RunningDatapath, XrayClient};

use crate::{helper::TunCleanup, ipc::Completion, network::Network, now_ms, Shared};

#[derive(Clone, Copy)]
pub(super) enum Intent {
    Connect(RunMode),
    Switch(RunMode),
}

enum Command {
    Start {
        node: NodeId,
        intent: Intent,
        completion: Completion,
        accepted: oneshot::Sender<Result<(), ErrorBody>>,
    },
    Configure(SettingsPatch, oneshot::Sender<Result<(), ErrorBody>>),
    Snapshot(oneshot::Sender<Result<tp_contract::protocol::Response, ErrorBody>>),
    Edit(
        RoutingEdit,
        oneshot::Sender<Result<tp_contract::protocol::Response, ErrorBody>>,
    ),
    Check(
        String,
        RunMode,
        oneshot::Sender<Result<tp_contract::model::RouteDecision, ErrorBody>>,
    ),
    Disconnect(Completion),
    Sample(oneshot::Sender<ConnectionView>),
}

#[derive(Clone)]
pub(super) struct Handle {
    commands: mpsc::Sender<Command>,
    view: watch::Receiver<ConnectionView>,
}

impl Handle {
    pub(super) async fn start(
        &self,
        node: NodeId,
        intent: Intent,
        completion: Completion,
    ) -> Result<(), ErrorBody> {
        let (accepted, reply) = oneshot::channel();
        self.send(Command::Start {
            node,
            intent,
            accepted,
            completion,
        })
        .await?;
        reply
            .await
            .map_err(|_| internal("Session stopped before acknowledging request"))?
    }

    pub(super) async fn configure(&self, patch: SettingsPatch) -> Result<(), ErrorBody> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Configure(patch, tx)).await?;
        rx.await
            .map_err(|_| internal("Session stopped before saving settings"))?
    }

    pub(super) async fn disconnect(&self, completion: Completion) -> Result<(), ErrorBody> {
        self.send(Command::Disconnect(completion)).await
    }

    async fn send(&self, command: Command) -> Result<(), ErrorBody> {
        self.commands
            .send(command)
            .await
            .map_err(|_| internal("Session task stopped"))
    }

    pub(super) async fn status(&self) -> ConnectionView {
        let view = self.view.borrow().clone();
        // Only proxy mode samples traffic counters. All other views are ready to read.
        if view.stage != Stage::Connected || view.mode != Some(RunMode::Proxy) {
            return view;
        }
        let (tx, rx) = oneshot::channel();
        if self.send(Command::Sample(tx)).await.is_ok() {
            if let Ok(sampled) = rx.await {
                return sampled;
            }
        }
        self.view.borrow().clone()
    }
}

const COMMAND_CAPACITY: usize = 16;

struct Commands {
    rx: mpsc::Receiver<Command>,
    // Multiple clients can cancel the same startup. All must wait for rollback.
    disconnects: Vec<Completion>,
}

struct Session {
    shared: Arc<Shared>,
    state: State,
    tun: TunCleanup,
    bundle_lock: Option<std::fs::File>,
    core: Option<Core>,
    stopping: watch::Receiver<bool>,
}

/// The log task and cached counters have the same lifetime as this child.
struct Core {
    // Preserve the actual origin even if a refresh changes the catalog while connected.
    source: PortalTarget,
    process: RunningDatapath,
    api_dir: tempfile::TempDir,
    xray_bin: std::path::PathBuf,
    routing: tp_xrayconf::LiveRouting,
    // None after an unconfirmed replacement: a lost reply doesn't tell us which set won.
    rules: Option<Arc<[tp_contract::model::TcpRule]>>,
    dns: Option<doh::Forwarder>,
    helper: Option<crate::helper::HelperClient>,
    logs: JoinHandle<()>,
    stats: Option<XrayClient>,
    sample: Option<(StatsView, Instant)>,
}

pub(super) fn spawn(
    daemon: crate::Daemon,
    stopping: watch::Receiver<bool>,
    observe: impl Fn() -> Network + Send + 'static,
) -> (Handle, JoinHandle<Result<(), ErrorBody>>) {
    let (commands, rx) = mpsc::channel(COMMAND_CAPACITY);
    let handle = Handle {
        commands,
        view: daemon.shared.bus.watch_connection(),
    };
    let session = Session {
        shared: daemon.shared,
        state: State::disconnected(),
        tun: daemon.tun,
        bundle_lock: daemon.bundle_lock,
        core: None,
        stopping,
    };
    (handle, tokio::spawn(session.run(rx, observe)))
}

impl Session {
    async fn run(
        mut self,
        rx: mpsc::Receiver<Command>,
        observe: impl Fn() -> Network + Send,
    ) -> Result<(), ErrorBody> {
        let mut commands = Commands {
            rx,
            disconnects: Vec::new(),
        };
        let result = self.serve(&mut commands, observe).await;
        let stopped = self.stop_core().await;
        // Even an unconfirmed process exit must not block the final rollback attempt.
        // If the helper fails, release leaves the record for the next bootstrap.
        self.tun.release().await?;
        result.and(stopped)
    }

    async fn serve(
        &mut self,
        commands: &mut Commands,
        observe: impl Fn() -> Network + Send,
    ) -> Result<(), ErrorBody> {
        let mut pending = None;
        let mut network = Network::default();
        let mut recovery: Option<Recovery> = None;
        while !*self.stopping.borrow() {
            if recovery.is_none() && self.state.stage() == Stage::Disconnected {
                network = Network::default();
                let mut result = Ok(());
                if !commands.disconnects.is_empty() && self.tun.protection.state.requires_release()
                {
                    // The helper may flush the filter before its reply reaches us.
                    self.tun.protection.state = KillSwitch::Unknown;
                    self.publish_protection();
                    result = self.tun.protection.release(&self.tun.socket).await;
                    if result.is_ok() {
                        self.state = State::disconnected();
                    }
                    self.publish();
                }
                // Switches and network recovery can be between cores without being idle.
                // Keep the lock even after a crash until the user releases protection.
                if !self.tun.protection.state.requires_release() {
                    self.bundle_lock = None;
                }
                for completion in commands.disconnects.drain(..) {
                    completion.finish(result.clone().map(|_| self.shared.bus.connection()));
                }
            }
            let command = tokio::select! {
                biased;
                _ = self.stopping.changed() => break,
                Some(online) = network.changed() => {
                    self.network_changed(online, &network, &mut recovery);
                    if recovery.is_some() {
                        live::cancel(&mut pending);
                    }
                    // The login page may need the service's own DNS before the path is usable.
                    if !online && recovery.is_some() && self.core.is_some() {
                        self.teardown(None, commands, &mut recovery).await?;
                    }
                    continue;
                }
                error = wait_for_exit(&mut self.core) => {
                    live::cancel(&mut pending);
                    self.teardown(recovery.is_none().then_some(error), commands, &mut recovery).await?;
                    continue;
                }
                result = live::complete(&mut pending) => {
                    self.finish_routing(result).await;
                    continue;
                }
                command = commands.rx.recv() => command,
                Some(node) = Recovery::ready(recovery.as_ref()) => {
                    let next = match self.state {
                        State::Connected { .. } => begin_switch(&self.state, node),
                        _ => begin_connect(&self.state, RunMode::Tun, node),
                    }?;
                    self.start(next, commands, &mut network, &mut recovery).await?;
                    continue;
                }
            };
            match command {
                None => break,
                Some(Command::Snapshot(reply)) => {
                    let unconfirmed = self.core.as_ref().is_some_and(|core| core.rules.is_none());
                    let _ = reply.send(live::snapshot(&self.shared, unconfirmed));
                }
                Some(command) if recovery.is_some() => {
                    if commands
                        .interrupt(command, &self.shared, &mut recovery)
                        .await
                    {
                        if self.core.is_some() {
                            self.teardown(None, commands, &mut recovery).await?;
                        } else if recovery.is_none() {
                            self.publish();
                        }
                    }
                }
                Some(Command::Sample(reply)) => {
                    // TODO: Make proxy sampling interruptible so a stalled StatsService cannot
                    // delay disconnect, shutdown or detection of an unexpected core exit.
                    if let Some(core) = &mut self.core {
                        core.sample_stats().await;
                    }
                    let _ = reply.send(self.publish());
                }
                Some(Command::Configure(patch, reply)) => {
                    let result = if self.state.stage() != Stage::Disconnected
                        || self.tun.protection.state.requires_release()
                    {
                        Err(conflict("Disconnect before changing the kill switch"))
                    } else {
                        self.shared.patch_settings(&patch).await.map(|()| {
                            if let Some(enabled) = patch.kill_switch {
                                self.tun.protection.set_enabled(enabled);
                            }
                            self.publish();
                        })
                    };
                    let _ = reply.send(result);
                }
                Some(Command::Edit(edit, reply)) => {
                    if live::updating(&pending) {
                        let _ = reply.send(Err(live::busy()));
                    } else {
                        live::cancel(&mut pending);
                        pending = self.edit(edit, reply).await;
                    }
                }
                Some(Command::Check(domain, mode, reply)) => {
                    if pending.is_some() {
                        let _ = reply.send(Err(live::busy()));
                    } else {
                        pending = self.live_check(domain, mode, reply);
                    }
                }
                Some(Command::Disconnect(completion)) => {
                    live::cancel(&mut pending);
                    commands.wait_for_disconnect(completion);
                    if self.state.stage() != Stage::Disconnected {
                        self.teardown(None, commands, &mut recovery).await?;
                    }
                }
                Some(Command::Start { accepted, .. }) if live::updating(&pending) => {
                    let _ = accepted.send(Err(live::busy()));
                }
                Some(Command::Start {
                    node,
                    intent,
                    accepted,
                    completion,
                }) => match self.accept(&node, intent, &network).await {
                    Ok(next) => {
                        live::cancel(&mut pending);
                        let _ = accepted.send(Ok(()));
                        if matches!(intent, Intent::Connect(RunMode::Tun)) {
                            network = observe();
                        }
                        self.start(next, commands, &mut network, &mut recovery)
                            .await?;
                        let view = self.shared.bus.connection();
                        let pending = recovery.as_ref().is_some_and(|r| r.node == node);
                        completion.finish(if view.stage == Stage::Connected || pending {
                            Ok(view)
                        } else {
                            Err(view
                                .last_error
                                .unwrap_or_else(|| conflict("Connection change cancelled")))
                        });
                    }
                    Err(error) => {
                        let _ = accepted.send(Err(error));
                    }
                },
            }
        }
        Ok(())
    }

    fn network_changed(&self, online: bool, network: &Network, recovery: &mut Option<Recovery>) {
        if let State::Connected {
            mode: RunMode::Tun,
            node_id,
            ..
        }
        | State::Connecting {
            mode: RunMode::Tun,
            node_id,
            ..
        } = &self.state
        {
            recovery.get_or_insert_with(|| {
                let mut pending = Recovery::new(node_id.clone(), network.clone());
                pending.pins = self.tun.protection.pins().cloned();
                pending
            });
        }
        if let Some(pending) = recovery {
            pending.network_changed(online, &self.shared);
        }
    }

    async fn start(
        &mut self,
        next: State,
        commands: &mut Commands,
        network: &mut Network,
        recovery: &mut Option<Recovery>,
    ) -> Result<(), ErrorBody> {
        let switching = self.state.stage() == Stage::Connected;
        if switching {
            // A switch goes directly from stopping the old core to starting its replacement.
            // Only a cancellation can leave us idle after rollback.
            if self.rollback(None, commands, recovery).await? || *self.stopping.borrow() {
                if recovery.is_none() && self.state.stage() == Stage::Disconnected {
                    self.publish();
                }
                return Ok(());
            }
        }
        self.state = next;
        if let Some(pending) = recovery {
            pending.limit = None;
        } else {
            self.publish();
        }
        let mut stopping = self.stopping.clone();
        let shared = self.shared.clone();
        let recovering = recovery.is_some();
        // A recovery switch needs the same locks. Drop the pending lock requests
        // before handling commands, retrying the read if the command is rejected.
        let inputs = loop {
            tokio::select! {
                biased;
                _ = stopping.changed() => return Ok(()),
                Some(online) = network.changed(), if switching || recovering => {
                    self.network_changed(online, network, recovery);
                    return self.teardown(None, commands, recovery).await;
                }
                inputs = self.connection_inputs() => break inputs,
                Some(command) = commands.rx.recv() => {
                    if commands.interrupt(command, &shared, recovery).await {
                        return self.teardown(None, commands, recovery).await;
                    }
                }
            }
        };
        // Hold the startup future across rejected commands. A replacement target or
        // a new path cancels this attempt and leaves recovery pending after rollback.
        let mut path_change = None;
        let cause = {
            let mut attempt = network.clone();
            let startup = async {
                let expected = attempt.prepare(recovering).await;
                self.connect(inputs?, expected.as_ref()).await?;
                Ok(attempt)
            };
            tokio::pin!(startup);
            loop {
                tokio::select! {
                    biased;
                    _ = stopping.changed() => return Ok(()),
                    Some(command) = commands.rx.recv() => {
                        if commands.interrupt(command, &shared, recovery).await {
                            break None;
                        }
                    }
                    Some(online) = network.changed(), if switching || recovering => {
                        path_change = Some(online);
                        break None;
                    }
                    result = &mut startup => {
                        *recovery = None;
                        match result {
                            Ok(observed) => {
                                *network = observed;
                                return Ok(());
                            }
                            Err(error) => break Some(error),
                        }
                    }
                }
            }
        };
        if let Some(online) = path_change {
            self.network_changed(online, network, recovery);
        }
        self.teardown(cause, commands, recovery).await?;
        Ok(())
    }

    async fn teardown(
        &mut self,
        cause: Option<ErrorBody>,
        commands: &mut Commands,
        recovery: &mut Option<Recovery>,
    ) -> Result<(), ErrorBody> {
        self.rollback(cause.as_ref(), commands, recovery).await?;
        if recovery.is_none() && self.state.stage() == Stage::Disconnected {
            self.publish();
            if let Some(error) = cause {
                self.shared
                    .emit_notice(NoticeSeverity::Error, error.code, error.message)
                    .await;
            }
        }
        Ok(())
    }

    /// Finish rollback even when a command supersedes the pending switch.
    async fn rollback(
        &mut self,
        cause: Option<&ErrorBody>,
        commands: &mut Commands,
        recovery: &mut Option<Recovery>,
    ) -> Result<bool, ErrorBody> {
        // An interrupted startup may have lost the helper's verification at commit.
        // Rollback can stall, so report uncertainty before waiting for cleanup.
        if self.state.stage() == Stage::Connecting && self.tun.protection.state.requires_release() {
            self.tun.protection.state = KillSwitch::Unknown;
            self.publish_protection();
        }
        if matches!(self.state.stage(), Stage::Connected | Stage::Connecting) {
            self.transition(Signal::Disconnected)?;
            if recovery.is_none() {
                self.publish();
            }
        }
        // A path change during a long rollback starts a new burst.
        if let Some(pending) = recovery {
            pending.limit = None;
        }
        let shared = Arc::clone(&self.shared);
        let mut superseded = false;
        let operation = self.disconnect(cause);
        tokio::pin!(operation);
        loop {
            tokio::select! {
                biased;
                Some(command) = commands.rx.recv() => {
                    superseded |= commands.interrupt(command, &shared, recovery).await;
                }
                result = &mut operation => break result?,
            }
        }
        Ok(superseded)
    }

    /// Check the current state and persist the selection before acknowledging an intent.
    async fn accept(
        &mut self,
        node: &NodeId,
        intent: Intent,
        network: &Network,
    ) -> Result<State, ErrorBody> {
        let next = match intent {
            Intent::Connect(mode) => begin_connect(&self.state, mode, node.clone()),
            Intent::Switch(_) => begin_switch(&self.state, node.clone()),
        }?;
        let State::Connecting { mode, .. } = next else {
            return Err(internal("Expected a connecting session"));
        };
        if matches!(intent, Intent::Switch(expected) if expected != mode) {
            return Err(conflict(
                "The active session uses a different mode. Check `tp status` before switching.",
            ));
        }
        if self.bundle_lock.is_none() {
            self.bundle_lock = self.shared.bundle.try_lock_shared()?;
        }
        if mode == RunMode::Proxy && self.tun.protection.state.requires_release() {
            return Err(conflict(
                "Release the kill switch before starting a local proxy",
            ));
        }
        if matches!(intent, Intent::Switch(_)) && self.tun.protection.state.requires_release() {
            // Resolve a new target over the old VPN before any teardown. Never open
            // general outbound DNS while a protected session is between tunnels.
            let spec = {
                let catalog = self.shared.catalog.lock().await;
                let (_, selected) = catalog.connection_entry(node)?;
                crate::catalog::Catalog::outbound(selected)
            };
            let (_, routes) = tokio::time::timeout(
                Duration::from_secs(5),
                connect::proxy_routes(&spec, self.tun.protection.state, None),
            )
            .await
            .map_err(|_| conflict("Could not resolve the new destination through the VPN"))??;
            // Startup can also reuse an old pin for an unreachable group member.
            // Check the same set of peers and bypass routes before persisting it.
            let pins = self.tun.protection.switch_pins(routes.dns);
            validate_pinned_routes(&spec, network, &pins).await?;
            // Refresh may have changed the target while DNS was in flight.
            let catalog = self.shared.catalog.lock().await;
            let (_, current) = catalog.connection_entry(node)?;
            if current.outbound != spec.outbound {
                return Err(conflict("Portal changed during switch. Try again."));
            }
            let previous = self.tun.protection.replace_pins(pins)?;
            if let Err(error) = self.shared.save_selection(node).await {
                self.tun.protection.replace_pins(previous)?;
                return Err(error);
            }
        } else {
            self.shared
                .select_node(node, mode, network, self.tun.protection.pins())
                .await?;
        }
        Ok(next)
    }

    fn transition(&mut self, signal: Signal) -> Result<(), ErrorBody> {
        self.state = apply(&self.state, signal, now_ms())?;
        Ok(())
    }

    fn advance(&mut self, signal: Signal) -> Result<(), ErrorBody> {
        self.transition(signal)?;
        // Connection phases belong to manual startup. Keep recovery visible until commit.
        if self.state.stage() == Stage::Connected
            || self.shared.bus.connection().stage == Stage::Connecting
        {
            self.publish();
        }
        Ok(())
    }

    fn publish_protection(&self) {
        let mut view = self.shared.bus.connection();
        if view.kill_switch != self.tun.protection.state {
            view.kill_switch = self.tun.protection.state;
            self.shared.publish_connection(&view);
        }
    }

    fn publish(&self) -> ConnectionView {
        let core = self.core.as_ref();
        let stats = core.and_then(|core| core.sample).map(|(sample, _)| sample);
        let mut view = tp_state::to_view(&self.state, stats, None);
        view.kill_switch = self.tun.protection.state;
        view.datapath.version = core.map(|core| core.process.version().to_owned());
        self.shared.publish_connection(&view);
        view
    }
}

async fn validate_pinned_routes(
    spec: &tp_xrayconf::OutboundSpec,
    network: &Network,
    pins: &crate::protection::Pins,
) -> Result<(), ErrorBody> {
    let (_, routes) = connect::proxy_routes(spec, KillSwitch::Armed, Some(pins)).await?;
    tp_xrayconf::normalized_pins(&routes.dns)?;
    connect::select_dns_upstream(network.has_ipv4_gateway(), &routes.bypass)?;
    Ok(())
}

impl Shared {
    async fn select_node(
        &self,
        node: &NodeId,
        mode: RunMode,
        network: &Network,
        pins: Option<&crate::protection::Pins>,
    ) -> Result<(), ErrorBody> {
        // A rejected switch must leave both the old core and saved selection alone.
        let catalog = self.catalog.lock().await;
        let (_, selected) = catalog.connection_entry(node)?;
        if mode == RunMode::Tun {
            if let Some(pins) = pins {
                // A recovery switch must use only previously known addresses.
                validate_pinned_routes(&crate::catalog::Catalog::outbound(selected), network, pins)
                    .await?;
            } else {
                let bypass = tp_subs::tunnel_hosts(&selected.outbound)?
                    .into_iter()
                    .filter_map(|host| host.parse().ok())
                    .collect();
                connect::select_dns_upstream(network.has_ipv4_gateway(), &bypass)?;
            }
        }
        self.save_selection(node).await
    }

    async fn save_selection(&self, node: &NodeId) -> Result<(), ErrorBody> {
        self.save_settings_patch(&SettingsPatch {
            selected_node: Some(node.clone()),
            ..Default::default()
        })
        .await
    }

    fn publish_connection(&self, view: &ConnectionView) {
        self.bus.publish(Event::State { view: view.clone() });
    }
}

impl Core {
    async fn sample_stats(&mut self) {
        let Some(client) = &self.stats else { return };
        if self
            .sample
            .is_some_and(|(_, at)| at.elapsed() < Duration::from_millis(100))
        {
            return;
        }
        self.sample = match client.sample(self.routing.direct_ip_tag()).await {
            Ok(view) => Some((view, Instant::now())),
            Err(error) => {
                tracing::warn!(%error, "Could not sample traffic statistics");
                None
            }
        };
    }
}

/// Outlives the old core so users can still switch targets or cancel
/// recovery while offline or during rollback.
struct Recovery {
    node: NodeId,
    network: Network,
    ready: Option<Instant>,
    limit: Option<Instant>,
    pins: Option<crate::protection::Pins>,
}

impl Recovery {
    fn new(node: NodeId, network: Network) -> Self {
        Self {
            node,
            network,
            ready: None,
            limit: None,
            pins: None,
        }
    }

    fn network_changed(&mut self, online: bool, shared: &Shared) {
        self.schedule(online, Instant::now());
        self.publish(shared);
    }

    /// Allow one quiet second for the path to settle. Cap the wait at four
    /// seconds so continuous changes cannot postpone recovery indefinitely.
    fn schedule(&mut self, online: bool, now: Instant) {
        if online {
            let limit = self.limit.get_or_insert(now + Duration::from_secs(4));
            self.ready = Some((*limit).min(now + Duration::from_secs(1)));
        } else {
            self.limit = None;
            self.ready = None;
        }
    }

    async fn ready(pending: Option<&Self>) -> Option<NodeId> {
        let pending = pending?;
        sleep_until(pending.ready?).await;
        Some(pending.node.clone())
    }

    fn publish(&self, shared: &Shared) {
        shared.publish_connection(&ConnectionView {
            stage: if self.ready.is_some() {
                Stage::Reconnecting
            } else {
                Stage::WaitingForNetwork
            },
            kill_switch: shared.bus.connection().kill_switch,
            node_id: Some(self.node.clone()),
            mode: Some(RunMode::Tun),
            ..Default::default()
        });
    }
}

impl Commands {
    fn wait_for_disconnect(&mut self, completion: Completion) {
        // A helper can retry cleanup indefinitely. Bound the number of retained
        // reply slots even if callers repeatedly time out and reconnect.
        if self.disconnects.len() >= COMMAND_CAPACITY {
            completion.finish(Err(conflict("Disconnect already in progress")));
        } else {
            self.disconnects.push(completion);
        }
    }

    /// A disconnect or new target can interrupt startup, but rollback must always finish.
    async fn interrupt(
        &mut self,
        command: Command,
        shared: &Shared,
        recovery: &mut Option<Recovery>,
    ) -> bool {
        match (command, recovery) {
            (Command::Disconnect(completion), pending) => {
                self.wait_for_disconnect(completion);
                if pending.take().is_some() {
                    shared.publish_connection(&ConnectionView {
                        stage: Stage::Disconnecting,
                        ..shared.bus.connection()
                    });
                }
                return true;
            }
            (
                Command::Start {
                    intent: Intent::Switch(RunMode::Tun),
                    node,
                    accepted,
                    completion,
                },
                Some(pending),
            ) => {
                let result = shared
                    .select_node(&node, RunMode::Tun, &pending.network, pending.pins.as_ref())
                    .await;
                let changed = result.is_ok() && node != pending.node;
                if changed {
                    pending.node = node;
                    pending.publish(shared);
                }
                if result.is_ok() {
                    // The target is saved, but recovery has not restored the VPN yet.
                    completion.finish(Ok(shared.bus.connection()));
                }
                let _ = accepted.send(result);
                return changed;
            }
            (Command::Start { accepted, .. } | Command::Configure(_, accepted), _) => {
                let _ = accepted.send(Err(conflict("A connection change is already in progress")));
            }
            // Keep reads and edits outside an incomplete connection change.
            (Command::Edit(_, reply) | Command::Snapshot(reply), _) => {
                let _ = reply.send(Err(live::busy()));
            }
            (Command::Check(_, _, reply), _) => {
                let _ = reply.send(Err(live::busy()));
            }
            (Command::Sample(reply), _) => {
                let _ = reply.send(shared.bus.connection());
            }
        }
        false
    }
}

async fn wait_for_exit(core: &mut Option<Core>) -> ErrorBody {
    match core {
        Some(core) => tokio::select! {
            result = core.process.wait_exit() => match result {
                Ok(code) => cleanup::interrupted(code),
                Err(error) => error,
            },
            _ = async {
                match &mut core.dns {
                    Some(dns) => dns.stopped().await,
                    None => std::future::pending().await,
                }
            } => conflict("Profile DNS stopped unexpectedly"),
            // A restarted helper removes all peer and utun exceptions even if
            // Xray is still running. The original socket's EOF invalidates readiness.
            _ = async {
                match &mut core.helper {
                    Some(helper) => helper.lost().await,
                    None => std::future::pending().await,
                }
            } => conflict("Lost connection to the kill switch helper"),
        },
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
