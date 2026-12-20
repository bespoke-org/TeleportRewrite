use super::*;
use tp_contract::model::{ConnectionView, RunMode, Stage};
use tp_contract::protocol::{Event, Frame, Outcome};

fn intent(action: &str, node_id: NodeId, mode: RunMode) -> Request {
    match action {
        "connect" => Request::Connect { node_id, mode },
        "switch" => Request::SwitchNode { node_id, mode },
        _ => panic!("unexpected action {action}"),
    }
}

#[tokio::test]
async fn action_timeout_includes_the_handshake() {
    let fixture = TestDaemon::new("deadline").await;
    for args in [
        "connect --id x",
        "switch Berlin",
        "disconnect",
        "portal test --id x",
    ] {
        let mut cli = fixture.cli(&args.split_whitespace().collect::<Vec<_>>());
        cli.options.timeout_ms = 25;
        // The socket accepts connections but never answers hello.
        let error = tokio::time::timeout(Duration::from_secs(2), execute(cli))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        assert!(error.message.contains("Timed out"));
    }
}

#[tokio::test]
async fn connect_and_switch_resolve_before_sending_an_intent() {
    use tp_contract::model::SettingsView;
    let fixture = TestDaemon::new("target").await;
    let nodes = vec![
        portal("a", "Berlin"),
        portal("b", "Berlin"),
        portal("c", "New York"),
    ];
    let cases: &[(&[&str], Option<&str>)] = &[
        (&["connect"], Some("b")),
        (&["connect"], None),
        (&["switch", "Berlin"], None),
        (&["connect", "New York"], Some("c")),
        (&["switch", "New York"], Some("c")),
        (&["switch", "--id", "a"], Some("a")),
        (&["connect", "--id", "New York"], Some("New York")),
    ];
    for &(args, expected) in cases {
        let cli = fixture.cli(args);
        let daemon = async {
            let mut conn = fixture.handshake(vec![Capability::TunMode]).await;
            if args.len() == 1 {
                let settings = SettingsView {
                    selected_node: expected.map(NodeId::new),
                    ..Default::default()
                };
                reply(
                    &mut conn,
                    Request::GetSettings,
                    Response::Settings(settings),
                )
                .await;
            } else if args[1] != "--id" {
                reply_nodes(&mut conn, nodes.clone()).await;
            }
            let Some(id) = expected else {
                assert!(conn.next_frame().await.is_err());
                return;
            };
            let request = intent(args[0], NodeId::new(id), RunMode::Tun);
            let rid = reply(&mut conn, request, Response::Accepted).await;
            let view = ConnectionView {
                stage: Stage::Connected,
                node_id: Some(NodeId::new(id)),
                mode: Some(RunMode::Tun),
                ..Default::default()
            };
            conn.send(Frame::response(rid, Outcome::ok(Response::Status(view))))
                .await
                .unwrap();
            if args.len() == 1 || args[1] == "--id" {
                // Simulate a daemon closing the socket on a large catalog response.
                assert!(matches!(
                    conn.next_frame().await.unwrap(),
                    Frame::Request {
                        request: Request::ListNodes { .. },
                        ..
                    }
                ));
            }
        };
        let (result, ()) = tokio::join!(execute(cli), daemon);
        if expected.is_some() {
            result.unwrap();
        } else {
            assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
        }
    }
}

#[tokio::test]
async fn only_the_request_outcome_can_confirm_a_vpn_connection() {
    use tp_contract::model::{Notice, NoticeSeverity};
    let fixture = TestDaemon::new("change").await;
    for (stage, mode, error) in [
        (Stage::Connected, RunMode::Tun, None),
        (Stage::Connected, RunMode::Proxy, Some(ErrorCode::Conflict)),
        (
            Stage::WaitingForNetwork,
            RunMode::Tun,
            Some(ErrorCode::Conflict),
        ),
        (
            Stage::Disconnected,
            RunMode::Tun,
            Some(ErrorCode::CoreExitedEarly),
        ),
    ] {
        let action = if stage == Stage::WaitingForNetwork {
            "switch"
        } else {
            "connect"
        };
        let cli = fixture.cli(&["--json", action, "--id", "b", "--timeout-ms", "1000"]);
        let daemon = async {
            let mut conn = fixture.handshake(vec![Capability::TunMode]).await;
            let node_id = NodeId::new("b");
            let rid = reply(
                &mut conn,
                intent(action, node_id.clone(), RunMode::Tun),
                Response::Accepted,
            )
            .await;
            let notice = Notice {
                severity: NoticeSeverity::Error,
                code: ErrorCode::Io,
                message: "previous attempt".into(),
                at_ms: 1,
            };
            conn.send(Frame::event(1, Event::Notice { notice }))
                .await
                .unwrap();
            conn.send(Frame::event(
                2,
                Event::State {
                    view: ConnectionView::default(),
                },
            ))
            .await
            .unwrap();
            let outcome = if stage == Stage::Disconnected {
                Outcome::error(ErrorBody::new(ErrorCode::CoreExitedEarly, "Startup failed"))
            } else {
                Outcome::ok(Response::Status(ConnectionView {
                    stage,
                    mode: Some(mode),
                    node_id: Some(node_id),
                    ..Default::default()
                }))
            };
            conn.send(Frame::response(rid, outcome)).await.unwrap();
        };
        let (result, ()) = tokio::join!(execute(cli), daemon);
        assert_eq!(result.err().map(|e| e.code), error);
    }
}

#[tokio::test]
async fn disconnect_releases_a_block_even_when_the_tunnel_is_down() {
    use tp_contract::model::KillSwitch;
    let fixture = TestDaemon::new("blocked").await;
    let cli = fixture.cli(&["disconnect"]);
    let daemon = async {
        let mut conn = fixture.handshake(vec![Capability::KillSwitch]).await;
        reply(
            &mut conn,
            Request::Status,
            Response::Status(ConnectionView {
                kill_switch: KillSwitch::Armed,
                ..Default::default()
            }),
        )
        .await;
        let id = reply(&mut conn, Request::Disconnect, Response::Accepted).await;
        conn.send(Frame::response(
            id,
            Outcome::ok(Response::Status(ConnectionView {
                kill_switch: KillSwitch::Enabled,
                ..Default::default()
            })),
        ))
        .await
        .unwrap();
    };
    let (result, ()) = tokio::join!(execute(cli), daemon);
    result.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn proxy_requires_explicit_consent_and_the_matching_capability() {
    let fixture = TestDaemon::new("proxy-cap").await;
    for (args, capability) in [
        ("connect Berlin", Capability::ProxyMode),
        ("switch Berlin", Capability::ProxyMode),
        ("connect --proxy Berlin", Capability::TunMode),
        ("switch --proxy Berlin", Capability::TunMode),
    ] {
        let cli = fixture.cli(&args.split_whitespace().collect::<Vec<_>>());
        let daemon = async {
            let mut conn = fixture.handshake(vec![capability]).await;
            assert!(conn.next_frame().await.is_err());
        };
        let (result, ()) = tokio::join!(execute(cli), daemon);
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::Unsupported);
        if capability == Capability::ProxyMode {
            assert!(error.message.contains("--proxy"));
        }
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn proxy_connect_and_switch_require_proxy_confirmation() {
    let fixture = TestDaemon::new("proxy").await;
    for action in ["connect", "switch"] {
        for mode in [RunMode::Proxy, RunMode::Tun] {
            let cli = fixture.cli(&[action, "--proxy", "--id", "a", "--json"]);
            let daemon = async {
                let mut conn = fixture.handshake(vec![Capability::ProxyMode]).await;
                let node_id = NodeId::new("a");
                let request = intent(action, node_id.clone(), RunMode::Proxy);
                let rid = reply(&mut conn, request, Response::Accepted).await;
                let view = ConnectionView {
                    stage: Stage::Connected,
                    node_id: Some(node_id),
                    mode: Some(mode),
                    ..Default::default()
                };
                conn.send(Frame::response(rid, Outcome::ok(Response::Status(view))))
                    .await
                    .unwrap();
            };
            let (result, ()) = tokio::join!(execute(cli), daemon);
            if mode == RunMode::Proxy {
                assert_eq!(result.unwrap(), 0);
            } else {
                assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_keeps_vpn_only_commands() {
    for action in ["connect", "switch"] {
        assert!(Cli::try_parse_from(["tp", action, "--proxy", "Berlin"]).is_err());
    }
}
