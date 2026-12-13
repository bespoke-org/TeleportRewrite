//! Test the tp-state transition matrix and invariants.
//!
//! Use independently specified string labels as a test oracle. Comparing apply against its own state
//! construction would not verify the contract.

use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{ConnectPhase, NodeId, RunMode, Stage, StatsView};
use tp_state::{apply, begin_connect, begin_switch, to_view, Signal, State};

fn node(id: &str) -> NodeId {
    NodeId::new(id)
}

fn boom() -> ErrorBody {
    ErrorBody::new(ErrorCode::CoreExitedEarly, "core exited before readiness")
}

/// Cover every state variant, including separate connecting modes because CoreReady diverges between proxy
/// and TUN.
fn states() -> Vec<State> {
    vec![
        State::Disconnected { last_error: None },
        State::Connecting {
            phase: ConnectPhase::PreparingConfig,
            mode: RunMode::Proxy,
            node_id: node("n1"),
            pid: None,
            ready_at_ms: None,
        },
        State::Connecting {
            phase: ConnectPhase::StartingCore,
            mode: RunMode::Proxy,
            node_id: node("n1"),
            pid: None,
            ready_at_ms: None,
        },
        State::Connecting {
            phase: ConnectPhase::AwaitingReady,
            mode: RunMode::Proxy,
            node_id: node("n1"),
            pid: Some(7),
            ready_at_ms: None,
        },
        State::Connecting {
            phase: ConnectPhase::AwaitingReady,
            mode: RunMode::Proxy,
            node_id: node("n1"),
            pid: Some(7),
            ready_at_ms: Some(1000),
        },
        State::Connecting {
            phase: ConnectPhase::AwaitingReady,
            mode: RunMode::Tun,
            node_id: node("n1"),
            pid: Some(7),
            ready_at_ms: None,
        },
        State::Connecting {
            phase: ConnectPhase::CommittingRoutes,
            mode: RunMode::Tun,
            node_id: node("n1"),
            pid: Some(7),
            ready_at_ms: Some(1000),
        },
        State::Connected {
            mode: RunMode::Proxy,
            node_id: node("n1"),
            pid: 7,
            ready_at_ms: 1000,
            connected_since_ms: 1000,
        },
        State::Connected {
            mode: RunMode::Tun,
            node_id: node("n1"),
            pid: 7,
            ready_at_ms: 1000,
            connected_since_ms: 2000,
        },
        State::Disconnecting {
            mode: RunMode::Proxy,
            node_id: node("n1"),
            pid: Some(7),
        },
        State::Disconnecting {
            mode: RunMode::Tun,
            node_id: node("n1"),
            pid: None,
        },
    ]
}

fn signals() -> Vec<(&'static str, Signal)> {
    vec![
        ("config_ready", Signal::ConfigReady),
        ("core_started", Signal::CoreStarted { pid: 8 }),
        ("core_ready", Signal::CoreReady { at_ms: 1234 }),
        ("traffic_verified", Signal::TrafficVerified),
        ("core_exited", Signal::CoreExited { error: boom() }),
        ("disconnected", Signal::Disconnected),
    ]
}

fn tag(state: &State) -> &'static str {
    match state {
        State::Disconnected { .. } => "disconnected",
        State::Connecting {
            phase: ConnectPhase::PreparingConfig,
            ..
        } => "preparing_config",
        State::Connecting {
            phase: ConnectPhase::StartingCore,
            ..
        } => "starting_core",
        State::Connecting {
            phase: ConnectPhase::AwaitingReady,
            mode: RunMode::Proxy,
            ready_at_ms: Some(_),
            ..
        } => "verifying_proxy",
        State::Connecting {
            phase: ConnectPhase::AwaitingReady,
            mode: RunMode::Proxy,
            ..
        } => "awaiting_ready_proxy",
        State::Connecting {
            phase: ConnectPhase::AwaitingReady,
            mode: RunMode::Tun,
            ..
        } => "awaiting_ready_tun",
        State::Connecting {
            phase: ConnectPhase::CommittingRoutes,
            ..
        } => "committing_routes",
        State::Connected {
            mode: RunMode::Proxy,
            ..
        } => "connected_proxy",
        State::Connected {
            mode: RunMode::Tun, ..
        } => "connected_tun",
        State::Disconnecting {
            mode: RunMode::Proxy,
            ..
        } => "disconnecting_proxy",
        State::Disconnecting {
            mode: RunMode::Tun, ..
        } => "disconnecting_tun",
    }
}

/// Handwritten contract: Err(()) requires Conflict. Any combination omitted here must fail, making an
/// unspecified transition visible to the test.
fn want(state_tag: &str, sig: &str) -> Result<&'static str, ()> {
    match (state_tag, sig) {
        // Connection progress
        ("preparing_config", "config_ready") => Ok("starting_core"),
        ("starting_core", "core_started") => Ok("awaiting_ready_proxy"),
        ("awaiting_ready_proxy", "core_ready") => Ok("verifying_proxy"),
        ("verifying_proxy", "traffic_verified") => Ok("connected_proxy"),
        ("awaiting_ready_tun", "core_ready") => Ok("committing_routes"),
        ("committing_routes", "traffic_verified") => Ok("connected_tun"),

        // Failures enter Disconnected
        ("preparing_config", "core_exited")
        | ("starting_core", "core_exited")
        | ("verifying_proxy", "core_exited")
        | ("awaiting_ready_proxy", "core_exited")
        | ("awaiting_ready_tun", "core_exited")
        | ("committing_routes", "core_exited")
        | ("connected_proxy", "core_exited")
        | ("connected_tun", "core_exited")
        | ("disconnecting_proxy", "core_exited")
        | ("disconnecting_tun", "core_exited") => Ok("disconnected"),

        // Disconnect intent
        ("connected_proxy", "disconnected") => Ok("disconnecting_proxy"),
        ("connected_tun", "disconnected") => Ok("disconnecting_tun"),
        ("preparing_config", "disconnected")
        | ("starting_core", "disconnected")
        | ("verifying_proxy", "disconnected")
        | ("awaiting_ready_proxy", "disconnected") => Ok("disconnecting_proxy"),
        ("awaiting_ready_tun", "disconnected") | ("committing_routes", "disconnected") => {
            Ok("disconnecting_tun")
        }

        // Teardown complete; a normal stop has no failure
        ("disconnecting_proxy", "disconnected") | ("disconnecting_tun", "disconnected") => {
            Ok("disconnected")
        }

        _ => Err(()),
    }
}

#[test]
fn transition_matrix_is_exhaustive() {
    let mut checked = 0;
    for state in states() {
        for (sig_name, signal) in signals() {
            checked += 1;
            let got = apply(&state, signal, 4242);
            let want = want(tag(&state), sig_name);
            let ctx = format!("{} + {}", tag(&state), sig_name);
            match (got, want) {
                (Ok(t), Ok(want_tag)) => {
                    assert_eq!(tag(&t), want_tag, "{ctx}: unexpected resulting state");
                    // Carry the real error into Disconnected on failure, and no error after a normal
                    // disconnect.
                    if sig_name == "core_exited" && want_tag == "disconnected" {
                        match &t {
                            State::Disconnected {
                                last_error: Some(e),
                            } => {
                                assert_eq!(e.code, ErrorCode::CoreExitedEarly, "{ctx}")
                            }
                            other => {
                                panic!("{ctx}: expected last_error after failure, got {other:?}")
                            }
                        }
                    }
                    if sig_name == "disconnected" && want_tag == "disconnected" {
                        assert_eq!(
                            t,
                            State::Disconnected { last_error: None },
                            "{ctx}: normal disconnect must have no failure"
                        );
                    }
                }
                (Err(e), Err(())) => {
                    assert_eq!(
                        e.code,
                        ErrorCode::Conflict,
                        "{ctx}: invalid transition must be conflict"
                    );
                }
                (got, want) => {
                    panic!("{ctx}: contract mismatch, got {got:?}, expected {want:?}");
                }
            }
        }
    }
    assert_eq!(checked, states().len() * signals().len());
}

#[test]
fn proxy_connect_only_reaches_connected_after_verification() {
    let started = begin_connect(&State::disconnected(), RunMode::Proxy, node("n1")).unwrap();
    assert_eq!(
        started,
        State::Connecting {
            phase: ConnectPhase::PreparingConfig,
            mode: RunMode::Proxy,
            node_id: node("n1"),
            pid: None,
            ready_at_ms: None,
        }
    );
    assert_ne!(started.stage(), Stage::Connected);

    let spawned = apply(&started, Signal::ConfigReady, 5).unwrap();
    assert_eq!(tag(&spawned), "starting_core");
    assert_ne!(spawned.stage(), Stage::Connected);

    let awaiting = apply(&spawned, Signal::CoreStarted { pid: 4242 }, 6).unwrap();
    assert_eq!(tag(&awaiting), "awaiting_ready_proxy");
    // The UI cannot report Connected before CoreReady.
    assert_ne!(awaiting.stage(), Stage::Connected);

    let ready = apply(&awaiting, Signal::CoreReady { at_ms: 1111 }, 1111).unwrap();
    assert_eq!(ready.stage(), Stage::Connecting);
    let connected = apply(&ready, Signal::TrafficVerified, 9999).unwrap();
    assert_eq!(
        connected,
        State::Connected {
            mode: RunMode::Proxy,
            node_id: node("n1"),
            pid: 4242,
            ready_at_ms: 1111,
            connected_since_ms: 9999,
        }
    );

    let view = to_view(&connected, None, None);
    assert_eq!(view.stage, Stage::Connected);
    assert_eq!(view.connected_since_ms, Some(9999));
    assert_eq!(view.datapath.pid, Some(4242));
    assert_eq!(view.datapath.ready_at_ms, Some(1111));
    // Unsampled is None, not zero.
    assert_eq!(view.stats, None);
    assert_eq!(view.node_id, Some(node("n1")));
    assert_eq!(view.mode, Some(RunMode::Proxy));
}

#[test]
fn tun_connect_requires_routes_before_connected() {
    let t = begin_connect(&State::disconnected(), RunMode::Tun, node("n2")).unwrap();
    let t = apply(&t, Signal::ConfigReady, 1).unwrap();
    let t = apply(&t, Signal::CoreStarted { pid: 11 }, 2).unwrap();
    let t = apply(&t, Signal::CoreReady { at_ms: 111 }, 3).unwrap();
    assert_eq!(tag(&t), "committing_routes");
    assert_ne!(t.stage(), Stage::Connected);

    let t = apply(&t, Signal::TrafficVerified, 777).unwrap();
    assert_eq!(
        t,
        State::Connected {
            mode: RunMode::Tun,
            node_id: node("n2"),
            pid: 11,
            ready_at_ms: 111,
            connected_since_ms: 777,
        }
    );
    let view = to_view(&t, None, None);
    assert_eq!(view.stage, Stage::Connected);
    // In TUN mode the core-ready time precedes the traffic verification time. Both reflect actual
    // observations.
    assert_eq!(view.datapath.ready_at_ms, Some(111));
    assert_eq!(view.connected_since_ms, Some(777));
}

#[test]
fn bare_signals_on_disconnected_are_conflict() {
    let state = State::disconnected();
    for (name, signal) in signals() {
        let err = apply(&state, signal, 1).expect_err("Disconnected should reject every signal");
        assert_eq!(err.code, ErrorCode::Conflict, "{name}");
    }
    // Explicit contract example: CoreReady while Disconnected.
    let err = apply(&state, Signal::CoreReady { at_ms: 1 }, 1).unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
}

#[test]
fn every_failure_path_lands_in_disconnected_with_error() {
    for state in states() {
        if matches!(state, State::Disconnected { .. }) {
            continue;
        }
        let error = boom();
        let t = apply(
            &state,
            Signal::CoreExited {
                error: error.clone(),
            },
            9,
        )
        .unwrap();
        match &t {
            State::Disconnected {
                last_error: Some(recorded),
            } => assert_eq!(recorded, &error),
            other => panic!("{other:?} is not Disconnected with last_error"),
        }
        // Show the recorded error even if the caller did not supply last_error.
        let view = to_view(&t, None, None);
        assert_eq!(view.stage, Stage::Disconnected);
        assert_eq!(view.last_error, Some(error));
    }
}

#[test]
fn disconnect_flow_reports_no_failure() {
    let connected = State::Connected {
        mode: RunMode::Proxy,
        node_id: node("n1"),
        pid: 7,
        ready_at_ms: 10,
        connected_since_ms: 10,
    };
    let t = apply(&connected, Signal::Disconnected, 11).unwrap();
    assert_eq!(tag(&t), "disconnecting_proxy");

    let t2 = apply(&t, Signal::Disconnected, 12).unwrap();
    assert_eq!(t2, State::Disconnected { last_error: None });
    assert_eq!(to_view(&t2, None, None).last_error, None);
}

#[test]
fn connection_view_never_claims_connected_unless_connected() {
    for state in states() {
        let view = to_view(&state, None, None);
        assert_eq!(view.stage, state.stage());
        if view.stage == Stage::Connected {
            assert!(
                matches!(state, State::Connected { .. }),
                "{state:?} incorrectly reported Connected"
            );
            assert!(view.connected_since_ms.is_some());
            assert!(view.datapath.pid.is_some());
        } else {
            assert_eq!(view.connected_since_ms, None, "{state:?}");
        }
    }
}

#[test]
fn stats_passthrough_and_error_precedence() {
    let stats = StatsView {
        uplink_bytes: 10,
        downlink_bytes: 20,
        sampled_at_ms: 30,
    };
    let view = to_view(&State::disconnected(), Some(stats), None);
    assert_eq!(view.stats, Some(stats));

    let recorded = boom();
    let newer = ErrorBody::new(ErrorCode::Io, "a later failure");
    let disconnected = State::Disconnected {
        last_error: Some(recorded.clone()),
    };
    assert_eq!(
        to_view(&disconnected, None, None).last_error,
        Some(recorded.clone())
    );
    assert_eq!(
        to_view(&disconnected, None, Some(newer.clone())).last_error,
        Some(newer)
    );
}

#[test]
fn begin_connect_rejects_non_idle_states() {
    for state in states() {
        let result = begin_connect(&state, RunMode::Proxy, node("n9"));
        if matches!(state, State::Disconnected { .. }) {
            assert!(result.is_ok());
        } else {
            assert_eq!(result.unwrap_err().code, ErrorCode::Conflict, "{state:?}");
        }
    }
}

#[test]
fn begin_switch_only_from_connected_and_preserves_mode() {
    let connected = State::Connected {
        mode: RunMode::Tun,
        node_id: node("old"),
        pid: 7,
        ready_at_ms: 10,
        connected_since_ms: 10,
    };
    let t = begin_switch(&connected, node("new")).unwrap();
    assert_eq!(
        t,
        State::Connecting {
            phase: ConnectPhase::PreparingConfig,
            mode: RunMode::Tun,
            node_id: node("new"),
            pid: None,
            ready_at_ms: None,
        }
    );

    // A failed switch stays Disconnected with last_error. Never restore the old node.
    let error = boom();
    let mut path = vec![t.clone()];
    let t1 = apply(&path[0], Signal::ConfigReady, 20).unwrap();
    path.push(t1.clone());
    let t2 = apply(
        &t1,
        Signal::CoreExited {
            error: error.clone(),
        },
        21,
    )
    .unwrap();
    path.push(t2.clone());
    for (i, state) in path.iter().enumerate() {
        match state {
            State::Connected { node_id, .. } => {
                panic!("step {i} returned to connected node {node_id}")
            }
            State::Connecting { node_id, .. } if node_id == &node("old") => {
                panic!("step {i} returned to the old node")
            }
            _ => {}
        }
    }
    assert_eq!(
        t2,
        State::Disconnected {
            last_error: Some(error)
        }
    );

    // Other stages reject a switch intent.
    for state in states() {
        let result = begin_switch(&state, node("new"));
        if matches!(state, State::Connected { .. }) {
            assert!(result.is_ok(), "{state:?}");
        } else {
            assert_eq!(result.unwrap_err().code, ErrorCode::Conflict, "{state:?}");
        }
    }
}

#[test]
fn transition_never_panics_on_any_pair() {
    // Enumerate every pair. No valid state can panic or return Internal; Internal is reserved for invariant
    // violations.
    for state in states() {
        for (_, signal) in signals() {
            match apply(&state, signal, 0) {
                Ok(t) => {
                    assert!(matches!(
                        t.stage(),
                        Stage::Disconnected
                            | Stage::Connecting
                            | Stage::Connected
                            | Stage::Disconnecting
                    ));
                }
                Err(e) => assert_eq!(e.code, ErrorCode::Conflict),
            }
        }
    }
    let _: fn(&State, Signal, u64) -> Result<State, ErrorBody> = apply;
}
