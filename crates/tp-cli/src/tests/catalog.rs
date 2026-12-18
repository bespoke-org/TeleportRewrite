use super::*;
use crate::args::PortalSort;
use crate::ipc::connect;
use tp_contract::model::{ConnectionView, ProbeResult, SettingsPatch, Stage};
use tp_contract::protocol::Event;

#[test]
fn exact_names_and_ids_never_guess_between_matches() {
    let nodes = [
        portal("a", "Berlin"),
        portal("b", "Berlin"),
        portal("c", "a"),
        portal("d", "New York"),
    ];
    assert_eq!(
        portals::resolve(&nodes, "New York", "--id").unwrap(),
        nodes[3].id
    );
    assert_eq!(portals::resolve(&nodes, "b", "--id").unwrap(), nodes[1].id);
    for query in ["berlin", "New", "New York "] {
        assert_eq!(
            portals::resolve(&nodes, query, "--id").unwrap_err().code,
            ErrorCode::NotFound
        );
    }
    let ambiguous = portals::resolve(&nodes, "Berlin", "--id").unwrap_err();
    assert!(ambiguous.message.contains("--id"));
    assert!(ambiguous.message.contains("a.example.invalid"));
    assert!(ambiguous.message.contains("b.example.invalid"));
    assert_eq!(
        portals::resolve(&nodes, "a", "--id").unwrap_err().code,
        ErrorCode::Conflict
    );
    assert!(Cli::try_parse_from(["tp", "switch"]).is_err());
    assert!(Cli::try_parse_from(["tp", "connect", "Berlin", "--id", "a"]).is_err());
    assert!(Cli::try_parse_from(["tp", "portal", "test", "--id", "a", "b"]).is_ok());
}

#[test]
fn copied_names_cannot_silently_select_a_different_portal() {
    let nodes = [portal("a", "West\n1"), portal("b", "West�1")];
    for list in [&nodes[..1], &nodes[..]] {
        let error = portals::resolve(list, "West�1", "--id").unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.message.contains("--id"));
    }
    for node in &nodes {
        assert!(output::label(&nodes, &node.id).contains(&node.endpoint));
    }
}

#[test]
fn search_combines_filters_before_sorting_and_limiting_cached_results() {
    let sub: tp_contract::model::SubscriptionView = serde_json::from_value(serde_json::json!({
        "id": "sub", "url": "https://example.invalid/private", "node_count": 4,
        "profile_title": "Personal"
    }))
    .unwrap();
    let mut nodes = vec![
        portal("a", "🇩🇪 Берлин"),
        portal("b", "Берлин 2"),
        portal("c", "Paris"),
        portal("d", "Берлин 3"),
        portal("e", "Берлин 4"),
    ];
    for n in &mut nodes[..4] {
        n.source = Some(tp_contract::model::NodeSource::Subscription { id: sub.id.clone() });
    }
    nodes[3].protocol = "trojan".into();
    let samples = [("a", 55), ("b", 22), ("c", 1), ("d", 2), ("e", 3)]
        .map(|(id, ms)| {
            (
                NodeId::new(id),
                ProbeResult::measured(NodeId::new(id), ms, 1),
            )
        })
        .into();
    let mut rows = portals::rows(nodes, &[sub], &samples, None);
    portals::filter(&mut rows, Some("SONAL"), &PortalFilters::default());
    assert_eq!(rows.len(), 4);
    rows[0].latency_ms = None;
    let filters = PortalFilters {
        source: Some("personal".into()),
        protocol: Some("VLESS".into()),
        sort: Some(PortalSort::Latency),
        limit: Some(1),
    };
    portals::filter(&mut rows, Some("бЕР"), &filters);
    assert_eq!(rows.len(), 1);
    let row = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(row["name"], "Берлин 2");
    assert_eq!(row["source_name"], "Personal");
    assert_eq!(row["latency_ms"], 22);
    assert!(row["connected"].is_null());
    assert!(!row.to_string().contains("private"));
    portals::filter(&mut rows, Some("absent"), &filters);
    assert!(rows.is_empty());
}

#[test]
fn table_handles_unicode_and_keeps_source_urls_out_of_text() {
    use tp_contract::model::{NodeSource, SubscriptionView};
    use unicode_width::UnicodeWidthStr;
    // An older daemon can still send the obsolete error field.
    let sub: SubscriptionView = serde_json::from_value(serde_json::json!({
        "id": "remote", "url": "https://user:secret@example.invalid/feed?token=secret",
        "node_count": 1, "last_error": {"code": "io", "message": "stale failure"}
    }))
    .unwrap();
    let subscriptions = std::slice::from_ref(&sub);
    let safe = subscriptions::json(&sub, false).unwrap();
    assert_eq!(safe["id"], "remote");
    for include_urls in [false, true] {
        let item = &subscriptions::json(&sub, include_urls).unwrap();
        assert!(item.get("last_error").is_none());
    }
    assert!(safe.get("url").is_none() && !safe.to_string().contains("secret"));
    assert_eq!(subscriptions::json(&sub, true).unwrap()["url"], sub.url);
    let list = output::subscription_list(subscriptions, false, 0, 80);
    assert!(list.contains("example.invalid") && !list.contains("secret"));
    assert!(!list.contains("stale failure"));
    let mut nodes = [
        portal("a", "東京"),
        portal("b", "Paris\n\x1b"),
        portal("c", "Berlin"),
    ];
    nodes[0].source = Some(NodeSource::Subscription { id: sub.id.clone() });
    let samples = [
        (
            nodes[0].id.clone(),
            ProbeResult::measured(nodes[0].id.clone(), 42, 1),
        ),
        (
            nodes[1].id.clone(),
            ProbeResult::failed(nodes[1].id.clone(), internal("failed"), 1),
        ),
    ]
    .into();
    let view = ConnectionView {
        stage: Stage::Connected,
        node_id: Some(nodes[0].id.clone()),
        ..Default::default()
    };
    let rows = portals::rows(nodes.into(), &[sub], &samples, Some(&view));
    let text = output::portal_list(&rows, false, 80);
    assert!(text.contains("● 東京") && text.contains("example.invalid"));
    assert!(!text.contains("secret") && !text.contains('\x1b'));
    assert!(text.contains("42 ms") && text.contains("Failed") && text.contains("—"));
    let positions: Vec<_> = text
        .lines()
        .skip(1)
        .map(|row| row.split_once("VLESS").unwrap().0.width())
        .collect();
    assert_eq!(positions.len(), 3);
    assert!(positions.iter().all(|n| *n == positions[0]));
}

#[tokio::test]
async fn listing_uses_only_cached_batches_and_never_marks_a_reconnect_target_active() {
    let dir = std::env::temp_dir().join(format!("tp-cli-list-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
    let nodes: Vec<_> = (0..257).map(|i| portal(&i.to_string(), "Berlin")).collect();
    let daemon = async {
        let mut conn = handshake(&server, vec![Capability::ProbeCache]).await;
        for batch in nodes.chunks(256) {
            let node_ids = batch.iter().map(|n| n.id.clone()).collect();
            let results = vec![ProbeResult::measured(batch[0].id.clone(), 42, 1)];
            reply(
                &mut conn,
                Request::CachedProbes { node_ids },
                Response::Probes { results },
            )
            .await;
        }
        reply(
            &mut conn,
            Request::Status,
            Response::Status(ConnectionView {
                stage: Stage::Reconnecting,
                node_id: Some(nodes[0].id.clone()),
                ..Default::default()
            }),
        )
        .await;
    };
    let render = async {
        let client = connect(Some(server.path()), None, &[]).await.unwrap();
        let rows = portals::overview(&client, nodes.clone()).await;
        output::portal_list(&rows, true, 120)
    };
    let (text, ()) = tokio::join!(render, daemon);
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(text.matches("42 ms").count(), 2);
    assert!(!text.contains('●'));
    assert!(text.contains("256.example.invalid:443"));
}

#[tokio::test]
async fn saving_a_portal_resolves_before_patching_and_never_switches() {
    let dir = std::env::temp_dir().join(format!("tp-cli-selection-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
    for name in ["Berlin", "Tokyo"] {
        let mut cli = parse(&["tp", "settings", "set", "--portal", name, "--json"]);
        cli.socket = Some(server.path().to_owned());
        let daemon = async {
            let mut conn = handshake(&server, vec![]).await;
            reply(
                &mut conn,
                Request::ListNodes { source: None },
                Response::Nodes {
                    nodes: vec![
                        portal("a", "Berlin"),
                        portal("b", "Berlin"),
                        portal("c", "Tokyo"),
                    ],
                },
            )
            .await;
            if name == "Tokyo" {
                reply(
                    &mut conn,
                    Request::PatchSettings {
                        patch: SettingsPatch {
                            selected_node: Some(NodeId::new("c")),
                            ..Default::default()
                        },
                    },
                    Response::Ok,
                )
                .await;
            }
            assert!(conn.next_frame().await.is_err());
        };
        let (result, ()) = tokio::join!(execute(cli), daemon);
        if name == "Berlin" {
            assert!(result.unwrap_err().message.contains("--selected-node"));
        } else {
            assert_eq!(result.unwrap(), 0);
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn probe_subscribes_only_to_results_before_submission() {
    use tp_contract::protocol::{Frame, Outcome};

    let dir = std::env::temp_dir().join(format!("tp-cli-burst-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
    let mut cli = parse(&[
        "tp",
        "--json",
        "portal",
        "test",
        "Berlin",
        "target",
        "--timeout-ms",
        "1000",
    ]);
    cli.socket = Some(server.path().to_owned());
    let daemon = async {
        let mut conn = handshake(&server, vec![Capability::Probe]).await;
        assert_eq!(subscription(&mut conn).await, [Topic::Probe]);
        reply(
            &mut conn,
            Request::ListNodes { source: None },
            Response::Nodes {
                nodes: vec![portal("target", "Berlin")],
            },
        )
        .await;
        let Frame::Request {
            id,
            request: Request::ProbeNodes { node_ids },
        } = conn.next_frame().await.unwrap()
        else {
            panic!("expected probe")
        };
        assert_eq!(node_ids, [NodeId::new("target")]);
        // An immediate result may arrive before the acceptance reply.
        let result = ProbeResult::measured(node_ids[0].clone(), 42, 1);
        conn.send(Frame::event(1, Event::Probe { result }))
            .await
            .unwrap();
        conn.send(Frame::response(id, Outcome::ok(Response::Accepted)))
            .await
            .unwrap();
    };
    let (result, ()) = tokio::join!(execute(cli), daemon);
    std::fs::remove_dir_all(dir).unwrap();
    result.unwrap();
}
