use super::*;
use tp_contract::model::{ConnectionView, RunMode, Stage};
use tp_contract::protocol::Event;

fn intent(action: &str, node_id: NodeId) -> Request {
    match action {
        "connect" => Request::Connect {
            node_id,
            mode: RunMode::Tun,
        },
        "switch" => Request::SwitchNode { node_id },
        _ => panic!("unexpected action {action}"),
    }
}

#[tokio::test]
async fn connect_and_switch_resolve_before_sending_an_intent() {
    use tp_contract::model::SettingsView;
    use tp_contract::protocol::Frame;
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
    ];
    for &(args, expected) in cases {
        let cli = fixture.cli(args);
        let daemon = async {
            let mut conn = fixture.handshake(vec![Capability::TunMode], None).await;
            subscribe(&mut conn, &[Topic::State, Topic::Notice]).await;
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
            let request = intent(args[0], NodeId::new(id));
            reply(&mut conn, request, Response::Accepted).await;
            let view = ConnectionView {
                stage: Stage::Connected,
                node_id: Some(NodeId::new(id)),
                mode: Some(RunMode::Tun),
                ..Default::default()
            };
            conn.send(Frame::event(1, Event::State { view }))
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
async fn clean_disconnect_requires_an_active_attempt_and_a_fresh_status() {
    use tp_contract::protocol::Frame;

    let fixture = TestDaemon::new("switch").await;
    for (action, outcome) in [
        ("switch", None),
        ("switch", Some(RunMode::Tun)),
        ("switch", Some(RunMode::Proxy)),
        ("connect", None),
        ("connect", Some(RunMode::Tun)),
        ("connect", Some(RunMode::Proxy)),
    ] {
        let cancelled = outcome.is_none();
        let cli = fixture.cli(&["--json", action, "--id", "b", "--timeout-ms", "1000"]);
        let daemon = async {
            let mut conn = fixture.handshake(vec![Capability::TunMode], None).await;
            subscribe(&mut conn, &[Topic::State, Topic::Notice]).await;
            let node_id = NodeId::new("b");
            let request = intent(action, node_id.clone());
            reply(&mut conn, request, Response::Accepted).await;
            let idle = ConnectionView::default();
            let starting = ConnectionView {
                stage: Stage::Connecting,
                node_id: Some(node_id),
                mode: Some(RunMode::Tun),
                ..Default::default()
            };
            let connected = ConnectionView {
                stage: Stage::Connected,
                mode: outcome,
                ..starting.clone()
            };
            let views = match (action, cancelled) {
                ("connect", false) => vec![idle.clone(), starting.clone(), connected.clone()],
                ("connect", true) => vec![idle.clone(), starting.clone(), idle.clone()],
                _ => vec![idle.clone()],
            };
            for (index, view) in views.into_iter().enumerate() {
                conn.send(Frame::event(index as u64 + 1, Event::State { view }))
                    .await
                    .unwrap();
            }
            if action == "connect" && !cancelled {
                // Ignore the old idle event before startup, even if a status would still be idle.
                assert!(conn.next_frame().await.is_err());
                return;
            }
            let current = match outcome {
                None => idle,
                Some(RunMode::Tun) => starting,
                Some(RunMode::Proxy) => connected.clone(),
            };
            reply(&mut conn, Request::Status, Response::Status(current)).await;
            if outcome == Some(RunMode::Tun) {
                conn.send(Frame::event(2, Event::State { view: connected }))
                    .await
                    .unwrap();
            }
        };
        let (result, ()) = tokio::join!(execute(cli), daemon);
        if outcome != Some(RunMode::Tun) {
            assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
        } else {
            result.unwrap();
        }
    }
}
