//! Only the session owner can rebuild a tunnel. Never persist an intent across daemon restarts.
use super::{wait_for_exit, Command, Intent, Session};
use crate::{network::Network, Shared};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep_until, Instant};
use tp_contract::error::{conflict, ErrorBody};
use tp_contract::model::{ConnectionView, NodeId, RunMode, SettingsPatch, Stage};
use tp_state::{begin_connect, State};

const SETTLE: Duration = Duration::from_secs(1);
const MAX_SETTLE: Duration = Duration::from_secs(4);

struct Recovery<'a> {
    target: NodeId,
    shared: Arc<Shared>,
    network: &'a mut Network,
    commands: &'a mut mpsc::Receiver<Command>,
    stopping: watch::Receiver<bool>,
}

enum Outcome {
    Finished(Result<(), ErrorBody>),
    Changed,
    Switched,
    Cancelled,
}

impl Session {
    pub(super) async fn recover(
        &mut self,
        commands: &mut mpsc::Receiver<Command>,
        network: &mut Network,
    ) -> Result<(), ErrorBody> {
        let State::Connected { node_id, .. } = &self.state else {
            unreachable!()
        };
        let mut recovery = Recovery {
            target: node_id.clone(),
            shared: self.shared.clone(),
            network,
            commands,
            stopping: self.stopping.clone(),
        };
        self.recovering = true;
        let result = recovery.run(self).await;
        self.recovering = false;
        if result.is_ok() && !*self.stopping.borrow() {
            self.publish();
        }
        result
    }
}

impl Recovery<'_> {
    fn publish(&self, stage: Stage) {
        self.shared.publish_connection(&ConnectionView {
            stage,
            node_id: Some(self.target.clone()),
            mode: Some(RunMode::Tun),
            ..Default::default()
        });
    }

    async fn run(&mut self, owner: &mut Session) -> Result<(), ErrorBody> {
        let mut deadline = Instant::now() + MAX_SETTLE;
        loop {
            let expected = self.network.borrow_and_update().clone();
            let online = expected.is_some();
            self.publish(if online {
                Stage::Reconnecting
            } else {
                Stage::WaitingForNetwork
            });
            // Keep the existing tunnel until a physical path has settled.
            let wait = async {
                tokio::select! {
                    _ = sleep_until((Instant::now() + SETTLE).min(deadline)), if online => Ok(()),
                    error = wait_for_exit(&mut owner.core) => Err(error),
                }
            };
            match self.drive(wait, false).await {
                Outcome::Changed => {
                    if !online {
                        deadline = Instant::now() + MAX_SETTLE;
                    }
                    continue;
                }
                Outcome::Cancelled => return self.finish(owner, None).await,
                // Never keep a dead or explicitly replaced core across an outage.
                Outcome::Switched | Outcome::Finished(Err(_)) => {
                    if owner.state.stage() != Stage::Disconnected && !self.cleanup(owner).await? {
                        return Ok(());
                    }
                    continue;
                }
                Outcome::Finished(Ok(())) => {}
            }
            if owner.state.stage() != Stage::Disconnected {
                if !self.cleanup(owner).await? {
                    return Ok(());
                }
                if self.network.has_changed().unwrap_or(false) {
                    continue;
                }
            }
            owner.commit(begin_connect(
                &owner.state,
                RunMode::Tun,
                self.target.clone(),
            )?);
            let outcome = self.drive(owner.connect(expected.as_ref()), false).await;
            match outcome {
                Outcome::Finished(Ok(())) => return Ok(()),
                Outcome::Finished(Err(error)) => return self.finish(owner, Some(error)).await,
                Outcome::Changed | Outcome::Switched => {}
                Outcome::Cancelled => return self.finish(owner, None).await,
            }
            if !self.cleanup(owner).await? {
                return Ok(());
            }
            deadline = Instant::now() + MAX_SETTLE;
        }
    }

    async fn finish(
        &mut self,
        owner: &mut Session,
        error: Option<ErrorBody>,
    ) -> Result<(), ErrorBody> {
        self.publish(Stage::Disconnecting);
        owner.teardown(error, self.commands).await?;
        Ok(())
    }

    async fn cleanup(&mut self, owner: &mut Session) -> Result<bool, ErrorBody> {
        match self.drive(owner.disconnect(None), true).await {
            Outcome::Finished(result) => result.map(|_| !*self.stopping.borrow()),
            Outcome::Cancelled => Ok(false),
            Outcome::Changed | Outcome::Switched => unreachable!(),
        }
    }

    // Never drop a cleanup future. A switch may update its replacement, and a
    // disconnect makes the cleanup final. Both can interrupt a pending startup.
    async fn drive(
        &mut self,
        work: impl std::future::Future<Output = Result<(), ErrorBody>>,
        cleaning: bool,
    ) -> Outcome {
        tokio::pin!(work);
        let mut cancelled = false;
        loop {
            tokio::select! {
                biased;
                _ = self.stopping.changed(), if !cleaning => return Outcome::Cancelled,
                Some(command) = self.commands.recv(), if !cancelled => match command {
                    Command::Disconnect => {
                        if !cleaning { return Outcome::Cancelled; }
                        cancelled = true;
                        self.publish(Stage::Disconnecting);
                    }
                    Command::Start { intent: Intent::Switch, node, accepted } => {
                        let result = self.shared.patch_settings(&SettingsPatch {
                            selected_node: Some(node.clone()), ..Default::default()
                        }).await;
                        let changed = result.is_ok() && self.target != node;
                        let _ = accepted.send(result);
                        if changed {
                            self.target = node;
                            self.publish(self.shared.bus.connection().stage);
                            if !cleaning { return Outcome::Switched; }
                        }
                    }
                    Command::Start { accepted, .. } | Command::Delete(_, accepted) => {
                        let _ = accepted.send(Err(conflict("A connection change is already in progress")));
                    }
                    Command::Sample(reply) => { let _ = reply.send(self.shared.bus.connection()); }
                },
                Ok(()) = self.network.changed(), if !cleaning => return Outcome::Changed,
                result = &mut work => {
                    if cancelled && result.is_ok() { return Outcome::Cancelled; }
                    return Outcome::Finished(result);
                }
            }
        }
    }
}
