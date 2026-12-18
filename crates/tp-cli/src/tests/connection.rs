use super::*;
use crate::connection::CONNECT_MODE;
use tp_contract::model::{ConnectionView, RunMode, Stage};
use tp_contract::protocol::Event;

#[tokio::test]
async fn connect_and_switch_resolve_before_sending_an_intent() {
    use tp_contract::model::SettingsView;
    use tp_contract::protocol::Frame;
    let dir = std::env::temp_dir().join(format!("tp-cli-target-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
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
        let mut cli = parse(&[&["tp"][..], args].concat());
        cli.socket = Some(server.path().to_owned());
        let daemon = async {
            let mut conn = handshake(&server, vec![Capability::TunMode]).await;
            subscription(&mut conn).await;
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
                reply(
                    &mut conn,
                    Request::ListNodes { source: None },
                    Response::Nodes {
                        nodes: nodes.clone(),
                    },
                )
                .await;
            }
            let Some(id) = expected else {
                assert!(conn.next_frame().await.is_err());
                return;
            };
            let node_id = NodeId::new(id);
            let request = if args[0] == "connect" {
                Request::Connect {
                    node_id,
                    mode: RunMode::Tun,
                }
            } else {
                Request::SwitchNode { node_id }
            };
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
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn clean_disconnect_requires_an_active_attempt_and_a_fresh_status() {
    use tp_contract::protocol::{Frame, Outcome};

    let dir = std::env::temp_dir().join(format!("tp-cli-switch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
    for (action, outcome) in [
        ("switch", None),
        ("switch", Some(RunMode::Tun)),
        ("switch", Some(RunMode::Proxy)),
        ("connect", None),
        ("connect", Some(RunMode::Tun)),
        ("connect", Some(RunMode::Proxy)),
    ] {
        let cancelled = outcome.is_none();
        let mut cli = parse(&["tp", "--json", action, "--id", "b", "--timeout-ms", "1000"]);
        cli.socket = Some(server.path().to_owned());
        let daemon = async {
            let mut conn = handshake(&server, vec![Capability::TunMode]).await;
            assert_eq!(subscription(&mut conn).await, [Topic::State, Topic::Notice]);
            let Frame::Request { id, request } = conn.next_frame().await.unwrap() else {
                panic!("expected command")
            };
            let node_id = match request {
                Request::SwitchNode { node_id } | Request::Connect { node_id, .. } => node_id,
                _ => panic!("expected connect or switch"),
            };
            conn.send(Frame::response(id, Outcome::ok(Response::Accepted)))
                .await
                .unwrap();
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
            let Frame::Request {
                id,
                request: Request::Status,
            } = conn.next_frame().await.unwrap()
            else {
                panic!("expected status")
            };
            let current = match outcome {
                None => idle,
                Some(RunMode::Tun) => starting,
                Some(RunMode::Proxy) => connected.clone(),
            };
            conn.send(Frame::response(id, Outcome::ok(Response::Status(current))))
                .await
                .unwrap();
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
    std::fs::remove_dir_all(dir).unwrap();
}

/// The CLI must request TUN just like the UI. Requesting proxy here used to select SOCKS silently,
/// similar to the silent downgrade in v1.2.2.
#[test]
fn connect_uses_tun_because_the_product_is_tun_only() {
    assert_eq!(CONNECT_MODE, RunMode::Tun);
}
