//! One task owns the session. Clients submit changes and read the latest published view.
//! A separate shutdown signal can wake the owner even during a teardown retry.

mod cleanup;
mod connect;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep_until, Instant};
use tp_contract::error::{conflict, internal, ErrorBody};
use tp_contract::model::{ConnectionView, NodeId, RunMode, SettingsPatch, Stage, StatsView};
use tp_contract::protocol::Event;
use tp_datapath::RunningDatapath;
use tp_state::{apply, begin_connect, begin_switch, Signal, State};
use tp_stats::StatsClient;

use crate::{catalog::PortalSource, helper::TunCleanup, network::Network, now_ms, Shared};

#[derive(Clone, Copy)]
pub(super) enum Intent {
    Connect(RunMode),
    Switch,
}

enum Command {
    Start {
        node: NodeId,
        intent: Intent,
        accepted: oneshot::Sender<Result<(), ErrorBody>>,
    },
    Delete(PortalSource, oneshot::Sender<Result<(), ErrorBody>>),
    Disconnect,
    Sample(oneshot::Sender<ConnectionView>),
}

#[derive(Clone)]
pub(super) struct Handle {
    commands: mpsc::Sender<Command>,
    view: watch::Receiver<ConnectionView>,
}

impl Handle {
    pub(super) async fn start(&self, node: NodeId, intent: Intent) -> Result<(), ErrorBody> {
        let (accepted, reply) = oneshot::channel();
        self.send(Command::Start {
            node,
            intent,
            accepted,
        })
        .await?;
        reply
            .await
            .map_err(|_| internal("Session stopped before acknowledging request"))?
    }

    // Serialize deletion with session intents so even the gap between switch stages is protected.
    pub(super) async fn delete(&self, target: PortalSource) -> Result<(), ErrorBody> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Delete(target, tx)).await?;
        rx.await
            .map_err(|_| internal("Session stopped before acknowledging deletion"))?
    }

    pub(super) async fn disconnect(&self) -> Result<(), ErrorBody> {
        self.send(Command::Disconnect).await
    }

    async fn send(&self, command: Command) -> Result<(), ErrorBody> {
        self.commands
            .send(command)
            .await
            .map_err(|_| internal("Session task stopped"))
    }

    pub(super) async fn status(&self) -> ConnectionView {
        let view = self.view.borrow().clone();
        // Only the internal proxy mode has a stats client. All other views are ready to read.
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

struct Session {
    shared: Arc<Shared>,
    state: State,
    tun: TunCleanup,
    core: Option<Core>,
    stopping: watch::Receiver<bool>,
}

/// The log task and cached counters have the same lifetime as this child.
struct Core {
    // Preserve the actual origin even if a refresh changes the catalog while connected.
    source: PortalSource,
    process: RunningDatapath,
    logs: JoinHandle<()>,
    stats: Option<StatsClient>,
    sample: Option<(StatsView, Instant)>,
}

pub(super) fn spawn(
    shared: Arc<Shared>,
    tun: TunCleanup,
    stopping: watch::Receiver<bool>,
    network: Network,
) -> (Handle, JoinHandle<Result<(), ErrorBody>>) {
    let (commands, rx) = mpsc::channel(16);
    let handle = Handle {
        commands,
        view: shared.bus.watch_connection(),
    };
    let session = Session {
        shared,
        state: State::disconnected(),
        tun,
        core: None,
        stopping,
    };
    (handle, tokio::spawn(session.run(rx, network)))
}

impl Session {
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        mut network: Network,
    ) -> Result<(), ErrorBody> {
        let result = self.serve(&mut commands, &mut network).await;
        let stopped = self.stop_core().await;
        // Even an unconfirmed process exit must not block the final rollback attempt.
        // If the helper fails, release leaves the record for the next bootstrap.
        self.tun.release().await?;
        result.and(stopped)
    }

    /// Only a connected TUN can start recovery. Once pending, recovery survives
    /// teardown so a switch or disconnect can still change what happens next.
    async fn serve(
        &mut self,
        commands: &mut mpsc::Receiver<Command>,
        network: &mut Network,
    ) -> Result<(), ErrorBody> {
        let mut recovery: Option<Recovery> = None;
        while !*self.stopping.borrow() {
            let active = match &self.state {
                State::Connected {
                    mode: RunMode::Tun,
                    node_id,
                    ..
                } => Some(node_id),
                _ => None,
            };
            let command = tokio::select! {
                biased;
                _ = self.stopping.changed() => break,
                Ok(()) = network.changed(), if active.is_some() || recovery.is_some() => {
                    if let Some(node) = active {
                        recovery.get_or_insert_with(|| Recovery { node: node.clone(), ready: None, limit: None });
                    }
                    if let Some(pending) = &mut recovery {
                        pending.network_changed(network, &self.shared);
                    }
                    continue;
                }
                error = wait_for_exit(&mut self.core) => {
                    self.teardown(recovery.is_none().then_some(error), commands, &mut recovery).await?;
                    continue;
                }
                command = commands.recv() => command,
                _ = Recovery::ready(recovery.as_ref()) => {
                    // Keep the old tunnel until the path settles. After cleanup, check
                    // commands and the latest path again before starting a replacement.
                    if self.core.is_some() {
                        self.teardown(None, commands, &mut recovery).await?;
                    } else if let Some(pending) = &mut recovery {
                        pending.limit = None;
                        let next = begin_connect(&self.state, RunMode::Tun, pending.node.clone())?;
                        self.start(next, commands, network, &mut recovery).await?;
                    }
                    continue;
                }
            };
            match command {
                None => break,
                Some(command) if recovery.is_some() => {
                    let effect = command.interrupt(&self.shared, &mut recovery).await;
                    if effect == CommandEffect::Continue {
                        continue;
                    }
                    if self.core.is_some() {
                        self.teardown(None, commands, &mut recovery).await?;
                    } else if effect == CommandEffect::Disconnect {
                        // The old tunnel was already released while waiting for a path.
                        self.publish();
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
                Some(Command::Delete(target, reply)) => {
                    let result = if self.core.as_ref().is_some_and(|core| core.source == target) {
                        Err(conflict(
                            "Switch destinations or disconnect before deleting the active portal",
                        ))
                    } else {
                        self.shared.delete(target).await
                    };
                    let _ = reply.send(result);
                }
                Some(Command::Disconnect) => {
                    self.teardown(None, commands, &mut recovery).await?;
                }
                Some(Command::Start {
                    node,
                    intent,
                    accepted,
                }) => match self.accept(&node, intent).await {
                    Ok(next) => {
                        let _ = accepted.send(Ok(()));
                        self.start(next, commands, network, &mut recovery).await?;
                    }
                    Err(error) => {
                        let _ = accepted.send(Err(error));
                    }
                },
            }
        }
        Ok(())
    }

    /// Start one attempt. A new uplink supersedes an in-flight recovery, which
    /// must roll back before the session can try the latest path.
    async fn start(
        &mut self,
        next: State,
        commands: &mut mpsc::Receiver<Command>,
        network: &mut Network,
        recovery: &mut Option<Recovery>,
    ) -> Result<(), ErrorBody> {
        if self.state.stage() == Stage::Connected {
            // A disconnect during a switch makes the old core's teardown final.
            let cancelled = self.teardown(None, commands, recovery).await?;
            if cancelled || *self.stopping.borrow() {
                return Ok(());
            }
        }
        let progress = Progress::for_operation(recovery.as_ref());
        if recovery.is_none() {
            network.mark_unchanged();
        }
        self.commit(next, progress);
        let mut stopping = self.stopping.clone();
        let shared = self.shared.clone();
        // Hold the startup future across rejected commands. A replacement target or
        // a new path cancels this attempt and leaves recovery pending after rollback.
        let cause = {
            let expected = recovery.as_ref().and_then(|_| network.borrow().clone());
            let startup = self.connect(expected.as_ref(), progress);
            tokio::pin!(startup);
            loop {
                tokio::select! {
                    biased;
                    _ = stopping.changed() => return Ok(()),
                    Some(command) = commands.recv() => {
                        if command.interrupt(&shared, recovery).await != CommandEffect::Continue {
                            break None;
                        }
                    }
                    Ok(()) = network.changed(), if recovery.is_some() => {
                        if let Some(pending) = recovery {
                            pending.network_changed(network, &shared);
                        }
                        break None;
                    }
                    result = &mut startup => {
                        *recovery = None;
                        match result {
                            Ok(()) => return Ok(()),
                            Err(error) => break Some(error),
                        }
                    }
                }
            }
        };
        self.teardown(cause, commands, recovery).await?;
        Ok(())
    }

    /// Finish cleanup even if the target changes. Return `true` if a disconnect
    /// cancelled the replacement while cleanup was in progress.
    async fn teardown(
        &mut self,
        cause: Option<ErrorBody>,
        commands: &mut mpsc::Receiver<Command>,
        recovery: &mut Option<Recovery>,
    ) -> Result<bool, ErrorBody> {
        // A path change during a long rollback starts a new burst.
        if let Some(pending) = recovery {
            pending.limit = None;
        }
        let progress = Progress::for_operation(recovery.as_ref());
        let shared = Arc::clone(&self.shared);
        let mut cancelled = false;
        {
            let operation = self.disconnect(cause, progress);
            tokio::pin!(operation);
            loop {
                tokio::select! {
                    biased;
                    Some(command) = commands.recv() => {
                        if command.interrupt(&shared, recovery).await == CommandEffect::Disconnect {
                            cancelled = true;
                        }
                    }
                    result = &mut operation => break result?,
                }
            }
        }
        if cancelled && progress == Progress::ConnectedOnly {
            self.publish();
        }
        Ok(cancelled)
    }

    /// Check the current state and persist the selection before acknowledging an intent.
    async fn accept(&self, node: &NodeId, intent: Intent) -> Result<State, ErrorBody> {
        let next = match intent {
            Intent::Connect(mode) => begin_connect(&self.state, mode, node.clone()),
            Intent::Switch => begin_switch(&self.state, node.clone()),
        }?;
        self.shared.select_node(node).await?;
        Ok(next)
    }

    fn advance(&mut self, signal: Signal, progress: Progress) -> Result<(), ErrorBody> {
        self.commit(apply(&self.state, signal, now_ms())?, progress);
        Ok(())
    }

    fn commit(&mut self, state: State, progress: Progress) {
        self.state = state;
        // During recovery the target stays visible until the replacement commits its routes.
        if progress == Progress::AllStages || self.state.stage() == Stage::Connected {
            self.publish();
        }
    }

    fn publish(&self) -> ConnectionView {
        let core = self.core.as_ref();
        let stats = core.and_then(|core| core.sample).map(|(sample, _)| sample);
        let mut view = tp_state::to_view(&self.state, stats, None);
        view.datapath.version = core.and_then(|core| core.process.version());
        self.shared.publish_connection(&view);
        view
    }
}

impl Shared {
    async fn select_node(&self, node: &NodeId) -> Result<(), ErrorBody> {
        self.patch_settings(&SettingsPatch {
            selected_node: Some(node.clone()),
            ..Default::default()
        })
        .await
    }

    /// Update the snapshot before notifying subscribers so a follow-up status
    /// request sees at least the state that triggered the event.
    fn publish_connection(&self, view: &ConnectionView) {
        self.bus.set_connection(view.clone());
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
        self.sample = match client.sample().await {
            Ok(view) => Some((view, Instant::now())),
            Err(error) => {
                tracing::warn!(%error, "Could not sample traffic statistics");
                None
            }
        };
    }
}

/// Which core transitions clients see during one startup or teardown.
/// During recovery, keep the target visible until the new tunnel commits its routes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Progress {
    AllStages,
    ConnectedOnly,
}

impl Progress {
    fn for_operation(recovery: Option<&Recovery>) -> Self {
        match recovery {
            Some(_) => Self::ConnectedOnly,
            None => Self::AllStages,
        }
    }
}

/// The destination to restore after an uplink change. A switch can replace
/// the target even while offline. Disconnect drops the pending recovery.
struct Recovery {
    node: NodeId,
    /// Earliest time to proceed with teardown or startup. Absent while offline.
    ready: Option<Instant>,
    /// Deadline for the current burst of changes, measured from its first usable path.
    limit: Option<Instant>,
}

impl Recovery {
    /// Consume the latest revision, including changes coalesced while cleanup ran.
    fn network_changed(&mut self, network: &mut Network, shared: &Shared) {
        self.schedule(network.borrow_and_update().is_some(), Instant::now());
        self.publish(shared);
    }

    /// Wait for one quiet second, capped at four seconds per burst. Losing the
    /// path clears both timers so the next usable path starts a fresh window.
    fn schedule(&mut self, online: bool, now: Instant) {
        if online {
            let limit = self.limit.get_or_insert(now + Duration::from_secs(4));
            self.ready = Some((*limit).min(now + Duration::from_secs(1)));
        } else {
            self.limit = None;
            self.ready = None;
        }
    }

    /// Wait indefinitely when offline or idle so only an external event wakes the session.
    async fn ready(pending: Option<&Self>) {
        match pending.and_then(|p| p.ready) {
            Some(at) => sleep_until(at).await,
            None => std::future::pending().await,
        }
    }

    /// Show the intended destination even if the old core is still running.
    fn publish(&self, shared: &Shared) {
        shared.publish_connection(&ConnectionView {
            stage: if self.ready.is_some() {
                Stage::Reconnecting
            } else {
                Stage::WaitingForNetwork
            },
            node_id: Some(self.node.clone()),
            mode: Some(RunMode::Tun),
            ..Default::default()
        });
    }
}

/// How a command affects the current attempt. A new target interrupts recovery
/// startup. A disconnect also clears the pending target.
#[derive(PartialEq, Eq)]
enum CommandEffect {
    Continue,
    Disconnect,
    Switch,
}

impl Command {
    /// Handle a command without dropping the in-flight operation. The caller
    /// may cancel startup based on the result, but must always finish rollback.
    async fn interrupt(self, shared: &Shared, recovery: &mut Option<Recovery>) -> CommandEffect {
        match (self, recovery) {
            (Command::Disconnect, pending) => {
                if pending.take().is_some() {
                    shared.publish_connection(&ConnectionView {
                        stage: Stage::Disconnecting,
                        ..shared.bus.connection()
                    });
                }
                return CommandEffect::Disconnect;
            }
            (
                Command::Start {
                    intent: Intent::Switch,
                    node,
                    accepted,
                },
                Some(pending),
            ) => {
                let result = shared.select_node(&node).await;
                let effect = if result.is_ok() && node != pending.node {
                    pending.node = node;
                    pending.publish(shared);
                    CommandEffect::Switch
                } else {
                    CommandEffect::Continue
                };
                let _ = accepted.send(result);
                return effect;
            }
            (Command::Start { accepted, .. } | Command::Delete(_, accepted), _) => {
                let _ = accepted.send(Err(conflict("A connection change is already in progress")));
            }
            (Command::Sample(reply), _) => {
                let _ = reply.send(shared.bus.connection());
            }
        }
        CommandEffect::Continue
    }
}

async fn wait_for_exit(core: &mut Option<Core>) -> ErrorBody {
    match core {
        Some(core) => match core.process.wait_exit().await {
            Ok(code) => cleanup::interrupted(code),
            Err(error) => error,
        },
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
