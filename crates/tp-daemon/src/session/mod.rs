//! One task owns the session. Clients submit changes and read the latest published view.
//! A separate shutdown signal can wake the owner even during a teardown retry.

mod cleanup;
mod connect;
mod recovery;

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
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
    recovering: bool,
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
        recovering: false,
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

    async fn serve(
        &mut self,
        commands: &mut mpsc::Receiver<Command>,
        network: &mut Network,
    ) -> Result<(), ErrorBody> {
        while !*self.stopping.borrow() {
            let active_tun = matches!(
                self.state,
                State::Connected {
                    mode: RunMode::Tun,
                    ..
                }
            );
            let command = tokio::select! {
                biased;
                _ = self.stopping.changed() => break,
                Ok(()) = network.changed(), if active_tun => {
                    self.recover(commands, network).await?;
                    continue;
                }
                error = wait_for_exit(&mut self.core) => {
                    self.teardown(Some(error), commands).await?;
                    continue;
                }
                command = commands.recv() => command,
            };
            match command {
                None => break,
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
                    self.teardown(None, commands).await?;
                }
                Some(Command::Start {
                    node,
                    intent,
                    accepted,
                }) => match self.accept(&node, intent).await {
                    Ok(next) => {
                        let _ = accepted.send(Ok(()));
                        self.start(next, commands, network).await?;
                    }
                    Err(error) => {
                        let _ = accepted.send(Err(error));
                    }
                },
            }
        }
        Ok(())
    }

    async fn start(
        &mut self,
        next: State,
        commands: &mut mpsc::Receiver<Command>,
        network: &mut Network,
    ) -> Result<(), ErrorBody> {
        if self.state.stage() == Stage::Connected {
            // A disconnect during a switch makes the old core's teardown final.
            let cancelled = self.teardown(None, commands).await?;
            if cancelled || *self.stopping.borrow() {
                return Ok(());
            }
        }
        // Events before this manual start belong to the old session.
        network.mark_unchanged();
        self.commit(next);
        // Startup records the TUN before taking its fd and stores the child at spawn.
        // Both disconnect and shutdown can interrupt a stalled helper call safely.
        let mut stopping = self.stopping.clone();
        let shared = Arc::clone(&self.shared);
        let cause = tokio::select! {
            biased;
            _ = stopping.wait_for(|stop| *stop) => return Ok(()),
            _ = next_disconnect(commands, &shared) => None,
            result = self.connect(None) => match result {
                Ok(()) => return Ok(()),
                Err(error) => Some(error),
            },
        };
        self.teardown(cause, commands).await?;
        Ok(())
    }

    /// Finish cleanup even if a disconnect arrives. Tell a pending switch to stop here.
    async fn teardown(
        &mut self,
        cause: Option<ErrorBody>,
        commands: &mut mpsc::Receiver<Command>,
    ) -> Result<bool, ErrorBody> {
        let shared = Arc::clone(&self.shared);
        let operation = self.disconnect(cause);
        tokio::pin!(operation);
        let mut cancelled = false;
        loop {
            tokio::select! {
                biased;
                Some(()) = next_disconnect(commands, &shared) => cancelled = true,
                result = &mut operation => return result.map(|()| cancelled),
            }
        }
    }

    /// Check the current state and persist the selection before acknowledging an intent.
    async fn accept(&self, node: &NodeId, intent: Intent) -> Result<State, ErrorBody> {
        let next = match intent {
            Intent::Connect(mode) => begin_connect(&self.state, mode, node.clone()),
            Intent::Switch => begin_switch(&self.state, node.clone()),
        }?;
        self.shared
            .patch_settings(&SettingsPatch {
                selected_node: Some(node.clone()),
                ..Default::default()
            })
            .await?;
        Ok(next)
    }

    fn advance(&mut self, signal: Signal) -> Result<(), ErrorBody> {
        self.commit(apply(&self.state, signal, now_ms())?);
        Ok(())
    }

    fn commit(&mut self, state: State) {
        self.state = state;
        // A recovery spans teardown and startup. Publish its target throughout both.
        if !self.recovering {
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

/// Serve the mailbox while a connection change is in progress. Only a disconnect can
/// change the outcome. A closed mailbox leaves the owner to finish cleanup.
async fn next_disconnect(commands: &mut mpsc::Receiver<Command>, shared: &Shared) -> Option<()> {
    while let Some(command) = commands.recv().await {
        match command {
            Command::Start { accepted, .. } | Command::Delete(_, accepted) => {
                let _ = accepted.send(Err(conflict("A connection change is already in progress")));
            }
            Command::Sample(reply) => {
                let _ = reply.send(shared.bus.connection());
            }
            Command::Disconnect => return Some(()),
        }
    }
    None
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
