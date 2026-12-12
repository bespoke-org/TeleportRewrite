//! tp-state: pure connection lifecycle state machine without I/O or tokio.
//!
//! Only State::to_view produces a ConnectionView. The UI should show Connected only when the state machine
//! has evidence, including when an early exit prevents readiness.
//!
//! Test the whole transition matrix without real processes, sockets or clocks.

use tp_contract::error::{conflict, internal, ErrorBody};
use tp_contract::model::{
    ConnectPhase, ConnectionView, DatapathView, NodeId, RunMode, Stage, StatsView,
};

/// The daemon reads public state fields to perform effects. Transitions go through [`begin_connect`],
/// [`begin_switch`] or [`apply`]. There is no setter that can declare the connection ready without
/// observing the corresponding signal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// Idle. last_error contains the cause of failure, or None after a normal disconnect.
    Disconnected { last_error: Option<ErrorBody> },
    /// Connecting. Set pid and ready_at_ms only after observing them.
    Connecting {
        phase: ConnectPhase,
        mode: RunMode,
        node_id: NodeId,
        pid: Option<u32>,
        ready_at_ms: Option<u64>,
    },
    /// Readiness established: the SOCKS listener accepted connections, or TUN default routes were
    /// committed.
    Connected {
        mode: RunMode,
        node_id: NodeId,
        pid: u32,
        /// Observed core-ready time from CoreReady.at_ms, used to calculate startup duration.
        ready_at_ms: u64,
        /// Time the state entered Connected. Equals ready_at_ms for proxy mode and the route commit time
        /// for TUN.
        connected_since_ms: u64,
    },
    /// Tearing down. A missing PID means the core never started, for example after cancellation before
    /// spawn.
    Disconnecting {
        mode: RunMode,
        node_id: NodeId,
        pid: Option<u32>,
    },
}

impl State {
    /// Initial state, with no recorded failure.
    pub fn disconnected() -> Self {
        State::Disconnected { last_error: None }
    }

    pub fn stage(&self) -> Stage {
        match self {
            State::Disconnected { .. } => Stage::Disconnected,
            State::Connecting { .. } => Stage::Connecting,
            State::Connected { .. } => Stage::Connected,
            State::Disconnecting { .. } => Stage::Disconnecting,
        }
    }
}

/// Observed signals describe external events. Connect and switch intents carry a mode and node ID and use
/// separate entry points ([`begin_connect`] and [`begin_switch`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    /// In Connecting/PreparingConfig, the config is on disk and the core may start. In Disconnected, the
    /// signal conflicts because no intent has been bound.
    ConfigReady,
    /// The OS assigned a PID to the newly started core.
    CoreStarted { pid: u32 },
    /// The core is reachable. Proxy mode has a working SOCKS listener; TUN still needs its route commit.
    CoreReady { at_ms: u64 },
    /// TUN default routes have been committed.
    RoutesCommitted,
    /// The data path failed or exited. This signal carries the actual error and is also used for
    /// config-generation and spawn failures.
    CoreExited { error: ErrorBody },
    /// While Connected or Connecting, request teardown and enter Disconnecting. While Disconnecting, finish
    /// teardown and enter Disconnected without an error.
    Disconnected,
}

/// Actions the caller must execute after the transition. The state machine does not perform side effects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    PrepareConfig,
    SpawnCore,
    AwaitCoreReady,
    /// Commit default routes in TUN mode.
    CommitRoutes,
    /// Stop the data path. This must be idempotent because the process may already have exited.
    StopCore,
    /// Publish the new state after each successful transition so the UI can update.
    PublishState,
}

/// New state and required actions for a transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    pub state: State,
    pub actions: Vec<Action>,
}

/// Entry point for a connect intent.
///
/// Signals omit mode and node_id. Allowing ConfigReady alone to start a connection from Disconnected would
/// leave the target unknown. Bind the user's intent once, then advance via observed signals.
pub fn begin_connect(
    state: &State,
    mode: RunMode,
    node_id: NodeId,
) -> Result<Transition, ErrorBody> {
    match state {
        State::Disconnected { .. } => Ok(Transition {
            state: State::Connecting {
                phase: ConnectPhase::PreparingConfig,
                mode,
                node_id,
                pid: None,
                ready_at_ms: None,
            },
            actions: vec![Action::PrepareConfig, Action::PublishState],
        }),
        other => Err(conflict(format!(
            "Cannot connect during stage {}; disconnect first",
            stage_str(other.stage())
        ))),
    }
}

/// Switch by stopping the old instance and starting a new connection to the selected node.
///
/// Avoid retaining the previous connection as an alternate path. If switching fails, finish Disconnected
/// with last_error instead of returning to the previous node.
pub fn begin_switch(state: &State, node_id: NodeId) -> Result<Transition, ErrorBody> {
    match state {
        State::Connected { mode, .. } => Ok(Transition {
            state: State::Connecting {
                phase: ConnectPhase::PreparingConfig,
                mode: *mode,
                node_id,
                // The old core is stopping and the new core has not started. Its PID is unknown.
                pid: None,
                ready_at_ms: None,
            },
            actions: vec![
                Action::StopCore,
                Action::PrepareConfig,
                Action::PublishState,
            ],
        }),
        State::Disconnected { .. } => Err(conflict(
            "Not connected; use connect to specify a node and mode",
        )),
        other => Err(conflict(format!(
            "Cannot switch nodes during stage {}",
            stage_str(other.stage())
        ))),
    }
}

/// An invalid transition returns Conflict without changing the caller's state. Such a transition indicates
/// a caller error.
pub fn apply(state: &State, signal: Signal, now_ms: u64) -> Result<Transition, ErrorBody> {
    use Action::{AwaitCoreReady, CommitRoutes, PublishState, SpawnCore, StopCore};
    use ConnectPhase::{AwaitingReady, CommittingRoutes, PreparingConfig, StartingCore};

    // Borrow the signal so the error branch can include it.
    match (state, &signal) {
        // Connection progress: each edge has a single predecessor.
        (
            State::Connecting {
                phase: PreparingConfig,
                mode,
                node_id,
                pid,
                ready_at_ms,
            },
            Signal::ConfigReady,
        ) => Ok(Transition {
            state: State::Connecting {
                phase: StartingCore,
                mode: *mode,
                node_id: node_id.clone(),
                pid: *pid,
                ready_at_ms: *ready_at_ms,
            },
            actions: vec![SpawnCore, PublishState],
        }),
        (
            State::Connecting {
                phase: StartingCore,
                mode,
                node_id,
                ready_at_ms,
                ..
            },
            Signal::CoreStarted { pid },
        ) => Ok(Transition {
            state: State::Connecting {
                phase: AwaitingReady,
                mode: *mode,
                node_id: node_id.clone(),
                pid: Some(*pid),
                ready_at_ms: *ready_at_ms,
            },
            actions: vec![AwaitCoreReady, PublishState],
        }),
        (
            State::Connecting {
                phase: AwaitingReady,
                mode: RunMode::Proxy,
                node_id,
                pid,
                ..
            },
            Signal::CoreReady { at_ms },
        ) => {
            let pid = *pid;
            Ok(Transition {
                state: State::Connected {
                    mode: RunMode::Proxy,
                    node_id: node_id.clone(),
                    pid: pid.ok_or_else(pid_missing)?,
                    ready_at_ms: *at_ms,
                    connected_since_ms: *at_ms,
                },
                actions: vec![PublishState],
            })
        }
        (
            State::Connecting {
                phase: AwaitingReady,
                mode: RunMode::Tun,
                node_id,
                pid,
                ..
            },
            Signal::CoreReady { at_ms },
        ) => Ok(Transition {
            state: State::Connecting {
                phase: CommittingRoutes,
                mode: RunMode::Tun,
                node_id: node_id.clone(),
                pid: *pid,
                ready_at_ms: Some(*at_ms),
            },
            actions: vec![CommitRoutes, PublishState],
        }),
        (
            State::Connecting {
                phase: CommittingRoutes,
                mode,
                node_id,
                pid,
                ready_at_ms,
            },
            Signal::RoutesCommitted,
        ) => {
            let pid = *pid;
            let ready_at_ms = *ready_at_ms;
            Ok(Transition {
                state: State::Connected {
                    mode: *mode,
                    node_id: node_id.clone(),
                    pid: pid.ok_or_else(pid_missing)?,
                    ready_at_ms: ready_at_ms.ok_or_else(ready_missing)?,
                    connected_since_ms: now_ms,
                },
                actions: vec![PublishState],
            })
        }

        // Failures enter Disconnected with their actual cause.
        (
            State::Connecting {
                phase: PreparingConfig,
                ..
            },
            Signal::CoreExited { error },
        ) => {
            // The core never started, so there is nothing to stop.
            Ok(Transition {
                state: State::Disconnected {
                    last_error: Some(error.clone()),
                },
                actions: vec![PublishState],
            })
        }
        (State::Connecting { .. }, Signal::CoreExited { error })
        | (State::Disconnecting { .. }, Signal::CoreExited { error })
        | (State::Connected { .. }, Signal::CoreExited { error }) => Ok(Transition {
            state: State::Disconnected {
                last_error: Some(error.clone()),
            },
            actions: vec![StopCore, PublishState],
        }),

        // Disconnect enters Disconnecting before Disconnected.
        (
            State::Connected {
                mode, node_id, pid, ..
            },
            Signal::Disconnected,
        ) => Ok(Transition {
            state: State::Disconnecting {
                mode: *mode,
                node_id: node_id.clone(),
                pid: Some(*pid),
            },
            actions: vec![StopCore, PublishState],
        }),
        (
            State::Connecting {
                mode, node_id, pid, ..
            },
            Signal::Disconnected,
        ) => Ok(Transition {
            state: State::Disconnecting {
                mode: *mode,
                node_id: node_id.clone(),
                pid: *pid,
            },
            actions: vec![StopCore, PublishState],
        }),
        (State::Disconnecting { .. }, Signal::Disconnected) => Ok(Transition {
            state: State::Disconnected { last_error: None },
            actions: vec![PublishState],
        }),

        // Every remaining state/signal pair is invalid.
        _ => Err(conflict(format!(
            "Invalid transition: state {} cannot accept signal {}",
            stage_str(state.stage()),
            signal_str(&signal)
        ))),
    }
}

/// Derive the ConnectionView from State.
///
/// Pass stats through. None means unsampled, which must be distinguishable from zero. If the caller omits
/// last_error, use the failure recorded by the state machine. A normal disconnect records None.
pub fn to_view(
    state: &State,
    stats: Option<StatsView>,
    last_error: Option<ErrorBody>,
) -> ConnectionView {
    match state {
        State::Disconnected {
            last_error: recorded,
        } => ConnectionView {
            stage: Stage::Disconnected,
            phase: None,
            mode: None,
            node_id: None,
            connected_since_ms: None,
            datapath: DatapathView::default(),
            stats,
            last_error: last_error.or_else(|| recorded.clone()),
        },
        State::Connecting {
            phase,
            mode,
            node_id,
            pid,
            ready_at_ms,
        } => ConnectionView {
            stage: Stage::Connecting,
            phase: Some(*phase),
            mode: Some(*mode),
            node_id: Some(node_id.clone()),
            connected_since_ms: None,
            datapath: DatapathView {
                pid: *pid,
                version: None,
                ready_at_ms: *ready_at_ms,
            },
            stats,
            last_error,
        },
        State::Connected {
            mode,
            node_id,
            pid,
            ready_at_ms,
            connected_since_ms,
        } => ConnectionView {
            stage: Stage::Connected,
            phase: None,
            mode: Some(*mode),
            node_id: Some(node_id.clone()),
            connected_since_ms: Some(*connected_since_ms),
            datapath: DatapathView {
                pid: Some(*pid),
                version: None,
                ready_at_ms: Some(*ready_at_ms),
            },
            stats,
            last_error,
        },
        State::Disconnecting { mode, node_id, pid } => ConnectionView {
            stage: Stage::Disconnecting,
            phase: None,
            mode: Some(*mode),
            node_id: Some(node_id.clone()),
            connected_since_ms: None,
            datapath: DatapathView {
                pid: *pid,
                version: None,
                ready_at_ms: None,
            },
            stats,
            last_error,
        },
    }
}

/// Report invariant violations, such as CoreReady before an observed PID.
fn pid_missing() -> ErrorBody {
    internal("State machine invariant violated: CoreReady with unknown core PID")
}

fn ready_missing() -> ErrorBody {
    internal("State machine invariant violated: RoutesCommitted without a CoreReady timestamp")
}

fn stage_str(stage: Stage) -> &'static str {
    match stage {
        Stage::Disconnected => "disconnected",
        Stage::Connecting => "connecting",
        Stage::Connected => "connected",
        Stage::Disconnecting => "disconnecting",
    }
}

fn signal_str(signal: &Signal) -> &'static str {
    match signal {
        Signal::ConfigReady => "config_ready",
        Signal::CoreStarted { .. } => "core_started",
        Signal::CoreReady { .. } => "core_ready",
        Signal::RoutesCommitted => "routes_committed",
        Signal::CoreExited { .. } => "core_exited",
        Signal::Disconnected => "disconnected",
    }
}
