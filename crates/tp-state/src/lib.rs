//! tp-state: pure connection lifecycle state machine without I/O or tokio.
//!
//! Only [`to_view`] can report a connected core. The daemon publishes a separate recovery
//! stage while replacing a tunnel, until the new core has satisfied the same readiness checks.
//!
//! Test the whole transition matrix without real processes, sockets or clocks.

use tp_contract::error::{conflict, internal, ErrorBody};
use tp_contract::model::{ConnectPhase, ConnectionView, NodeId, RunMode, Stage, StatsView};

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

/// Entry point for a connect intent.
///
/// Signals omit mode and node_id. Allowing ConfigReady alone to start a connection from Disconnected would
/// leave the target unknown. Bind the user's intent once, then advance via observed signals.
pub fn begin_connect(state: &State, mode: RunMode, node_id: NodeId) -> Result<State, ErrorBody> {
    match state {
        State::Disconnected { .. } => Ok(State::Connecting {
            phase: ConnectPhase::PreparingConfig,
            mode,
            node_id,
            pid: None,
            ready_at_ms: None,
        }),
        other => Err(conflict(format!(
            "Cannot connect during stage {}; disconnect first",
            other.stage().as_str()
        ))),
    }
}

/// Switch by stopping the old instance and starting a new connection to the selected node.
///
/// Avoid retaining the previous connection as an alternate path. If switching fails, finish Disconnected
/// with last_error instead of returning to the previous node.
pub fn begin_switch(state: &State, node_id: NodeId) -> Result<State, ErrorBody> {
    match state {
        State::Connected { mode, .. } => Ok(State::Connecting {
            phase: ConnectPhase::PreparingConfig,
            mode: *mode,
            node_id,
            // The old core is stopping and the new core has not started. Its PID is unknown.
            pid: None,
            ready_at_ms: None,
        }),
        State::Disconnected { .. } => Err(conflict(
            "Not connected. Start a connection before switching portals.",
        )),
        other => Err(conflict(format!(
            "Cannot switch nodes during stage {}",
            other.stage().as_str()
        ))),
    }
}

/// An invalid transition returns Conflict without changing the caller's state. Such a transition indicates
/// a caller error.
pub fn apply(state: &State, signal: Signal, now_ms: u64) -> Result<State, ErrorBody> {
    use ConnectPhase::{AwaitingReady, CommittingRoutes, PreparingConfig, StartingCore};

    let invalid = || {
        conflict(format!(
            "Invalid transition: state {} cannot accept signal {}",
            state.stage().as_str(),
            signal_str(&signal)
        ))
    };
    match (state, &signal) {
        (State::Disconnected { .. }, _) => Err(invalid()),
        (_, Signal::CoreExited { error }) => Ok(State::Disconnected {
            last_error: Some(error.clone()),
        }),
        (State::Disconnecting { .. }, Signal::Disconnected) => Ok(State::disconnected()),
        (
            State::Connected {
                mode, node_id, pid, ..
            },
            Signal::Disconnected,
        ) => Ok(State::Disconnecting {
            mode: *mode,
            node_id: node_id.clone(),
            pid: Some(*pid),
        }),
        (
            State::Connecting {
                phase,
                mode,
                node_id,
                pid,
                ready_at_ms,
            },
            event,
        ) => {
            let advance = |phase, pid, ready_at_ms| {
                Ok(State::Connecting {
                    phase,
                    mode: *mode,
                    node_id: node_id.clone(),
                    pid,
                    ready_at_ms,
                })
            };
            match (phase, event) {
                (PreparingConfig, Signal::ConfigReady) => advance(StartingCore, *pid, *ready_at_ms),
                (StartingCore, Signal::CoreStarted { pid }) => {
                    advance(AwaitingReady, Some(*pid), *ready_at_ms)
                }
                (AwaitingReady, Signal::CoreReady { at_ms }) if *mode == RunMode::Tun => {
                    advance(CommittingRoutes, *pid, Some(*at_ms))
                }
                (AwaitingReady, Signal::CoreReady { at_ms }) => Ok(State::Connected {
                    mode: *mode,
                    node_id: node_id.clone(),
                    pid: pid.ok_or_else(pid_missing)?,
                    ready_at_ms: *at_ms,
                    connected_since_ms: *at_ms,
                }),
                (CommittingRoutes, Signal::RoutesCommitted) => Ok(State::Connected {
                    mode: *mode,
                    node_id: node_id.clone(),
                    pid: pid.ok_or_else(pid_missing)?,
                    ready_at_ms: ready_at_ms.ok_or_else(ready_missing)?,
                    connected_since_ms: now_ms,
                }),
                (_, Signal::Disconnected) => Ok(State::Disconnecting {
                    mode: *mode,
                    node_id: node_id.clone(),
                    pid: *pid,
                }),
                _ => Err(invalid()),
            }
        }
        _ => Err(invalid()),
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
    let mut view = ConnectionView {
        stage: state.stage(),
        stats,
        last_error,
        ..Default::default()
    };
    match state {
        State::Disconnected {
            last_error: recorded,
        } => {
            view.last_error = view.last_error.or_else(|| recorded.clone());
        }
        State::Connecting {
            phase,
            mode,
            node_id,
            pid,
            ready_at_ms,
        } => {
            view.phase = Some(*phase);
            view.mode = Some(*mode);
            view.node_id = Some(node_id.clone());
            view.datapath.pid = *pid;
            view.datapath.ready_at_ms = *ready_at_ms;
        }
        State::Connected {
            mode,
            node_id,
            pid,
            ready_at_ms,
            connected_since_ms,
        } => {
            view.mode = Some(*mode);
            view.node_id = Some(node_id.clone());
            view.connected_since_ms = Some(*connected_since_ms);
            view.datapath.pid = Some(*pid);
            view.datapath.ready_at_ms = Some(*ready_at_ms);
        }
        State::Disconnecting { mode, node_id, pid } => {
            view.mode = Some(*mode);
            view.node_id = Some(node_id.clone());
            view.datapath.pid = *pid;
        }
    }
    view
}

/// Report invariant violations, such as CoreReady before an observed PID.
fn pid_missing() -> ErrorBody {
    internal("State machine invariant violated: CoreReady with unknown core PID")
}

fn ready_missing() -> ErrorBody {
    internal("State machine invariant violated: RoutesCommitted without a CoreReady timestamp")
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
