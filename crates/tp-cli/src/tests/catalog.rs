use super::*;
use crate::ipc::Handshake;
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
    let link = "vless://test-secret@example.invalid";
    let duplicates = [portal("a", link), portal("b", link)];
    for items in [&nodes[..], &duplicates[..]] {
        let error = portals::resolve(items, link, "--id").unwrap_err();
        assert!(!error.message.contains("test-secret"));
    }
    let ambiguous = portals::resolve(&nodes, "Berlin", "--id").unwrap_err();
    assert!(ambiguous.message.contains("--id"));
    assert!(ambiguous.message.contains("a.example.invalid"));
    assert!(ambiguous.message.contains("b.example.invalid"));
    assert_eq!(
        portals::resolve(&nodes, "a", "--id").unwrap_err().code,
        ErrorCode::Conflict
    );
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

#[tokio::test]
async fn search_only_requests_samples_needed_for_the_result() {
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
    let fixture = TestDaemon::new("search").await;
    let daemon = async {
        let mut conn = fixture
            .handshake(vec![Capability::Subscriptions, Capability::ProbeCache])
            .await;
        for expected in [&["a", "b"][..], &["b"], &["a"], &[]] {
            reply(
                &mut conn,
                Request::ListSubscriptions { summary: true },
                Response::Subscriptions {
                    subscriptions: vec![sub.clone()],
                },
            )
            .await;
            if expected.is_empty() {
                assert!(matches!(
                    conn.next_frame().await.unwrap(),
                    tp_contract::protocol::Frame::Request {
                        request: Request::ListSubscriptions { summary: true },
                        ..
                    }
                ));
                break;
            }
            let node_ids = expected.iter().map(|id| NodeId::new(*id)).collect();
            let results = vec![ProbeResult::measured(
                NodeId::new(*expected.last().unwrap()),
                22,
                1,
            )];
            reply(
                &mut conn,
                Request::CachedProbes { node_ids },
                Response::Probes { results },
            )
            .await;
            reply(
                &mut conn,
                Request::Status,
                Response::Status(ConnectionView::default()),
            )
            .await;
        }
    };
    let render = async {
        let client = Handshake::Standard(&[])
            .connect(Some(fixture.server.path()))
            .await
            .unwrap();
        let mut filters = PortalFilters {
            source: Some("personal".into()),
            protocol: Some("VLESS".into()),
            sort: Some(crate::args::PortalSort::Latency),
            limit: Some(1),
        };
        let rows = portals::overview(&client, nodes.clone(), Some("бЕР"), &filters)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        let row = serde_json::to_value(&rows[0]).unwrap();
        assert_eq!(row["name"], "Берлин 2");
        assert_eq!(row["source_name"], "Personal");
        assert_eq!(row["latency_ms"], 22);
        assert!(!row.to_string().contains("private"));
        filters.sort = Some(crate::args::PortalSort::Name);
        portals::overview(&client, nodes.clone(), Some("бЕР"), &filters)
            .await
            .unwrap();
        filters.sort = None;
        portals::overview(&client, nodes.clone(), Some("SONAL"), &filters)
            .await
            .unwrap();
        assert!(
            portals::overview(&client, nodes.clone(), Some("absent"), &filters)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(portals::overview(&client, nodes, Some("SONAL"), &filters)
            .await
            .is_err());
    };
    tokio::join!(render, daemon);
}

#[test]
fn table_handles_unicode_and_keeps_source_urls_out_of_text() {
    use tp_contract::model::{NodeSource, SubscriptionView};
    use unicode_width::UnicodeWidthStr;
    // An older daemon can still send the obsolete error field.
    let sub: SubscriptionView = serde_json::from_value(serde_json::json!({
        "id": "remote", "url": "https://user:secret@example.invalid/feed?token=secret",
        "support_url": "https://help.invalid/secret",
        "profile_web_page_url": "https://account.invalid/?token=secret",
        "node_count": 1, "last_error": {"code": "io", "message": "stale failure"}
    }))
    .unwrap();
    let subscriptions = std::slice::from_ref(&sub);
    let safe = subscriptions::json(&sub, false).unwrap();
    let full = subscriptions::json(&sub, true).unwrap();
    assert_eq!(safe["id"], "remote");
    assert!(safe.get("last_error").is_none() && full.get("last_error").is_none());
    assert!(safe.get("url").is_none() && !safe.to_string().contains("secret"));
    assert_eq!(full["url"], sub.url);
    assert_eq!(full["support_url"], "https://help.invalid/secret");
    assert_eq!(
        full["profile_web_page_url"],
        "https://account.invalid/?token=secret"
    );
    assert!(!output::subscription_details(&sub, 0).contains("secret"));
    let list = output::subscription_list(subscriptions, false, 0, 80);
    assert!(list.contains("example.invalid") && !list.contains("secret"));
    assert!(!list.contains("stale failure"));
    let mut nodes = [
        portal("a", "東京"),
        portal("b", "Paris\n\x1b"),
        portal("c", "Berlin"),
    ];
    nodes[0].source = Some(NodeSource::Subscription { id: sub.id.clone() });
    nodes[0].probe = Some(ProbeResult::measured(nodes[0].id.clone(), 42, 1));
    nodes[1].probe = Some(ProbeResult::failed(
        nodes[1].id.clone(),
        internal("failed"),
        1,
    ));
    let view = ConnectionView {
        stage: Stage::Connected,
        node_id: Some(nodes[0].id.clone()),
        ..Default::default()
    };
    let rows = portals::rows(
        nodes.into(),
        &portals::source_names(subscriptions),
        &Default::default(),
        Some(&view),
    );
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
    let fixture = TestDaemon::new("list").await;
    let nodes: Vec<_> = (0..257).map(|i| portal(&i.to_string(), "Berlin")).collect();
    let daemon = async {
        let mut conn = fixture.handshake(vec![Capability::ProbeCache]).await;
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
        let client = Handshake::Standard(&[])
            .connect(Some(fixture.server.path()))
            .await
            .unwrap();
        let rows = portals::overview(&client, nodes.clone(), None, &PortalFilters::default())
            .await
            .unwrap();
        output::portal_list(&rows, true, 120)
    };
    let (text, ()) = tokio::join!(render, daemon);
    assert_eq!(text.matches("42 ms").count(), 2);
    assert!(!text.contains('●'));
    assert!(text.contains("256.example.invalid:443"));
}

#[tokio::test]
async fn saving_a_portal_resolves_before_patching_and_never_switches() {
    let fixture = TestDaemon::new("selection").await;
    for name in ["Berlin", "Tokyo"] {
        let cli = fixture.cli(&["settings", "set", "--portal", name, "--json"]);
        let daemon = async {
            let mut conn = fixture.handshake(vec![]).await;
            let nodes = vec![
                portal("a", "Berlin"),
                portal("b", "Berlin"),
                portal("c", "Tokyo"),
            ];
            reply_nodes(&mut conn, nodes).await;
            if name == "Tokyo" {
                let patch = SettingsPatch {
                    selected_node: Some(NodeId::new("c")),
                    ..Default::default()
                };
                reply(
                    &mut conn,
                    Request::PatchSettings { patch },
                    Response::Ok { warning: None },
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
}

#[tokio::test]
async fn probe_uses_the_private_result_even_when_the_same_portal_is_being_checked() {
    use tp_contract::protocol::{Frame, Outcome};

    let fixture = TestDaemon::new("burst").await;
    let measure = async {
        let client = Handshake::Standard(&[])
            .connect(Some(fixture.server.path()))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        portals::probe::measure(
            &client,
            vec!["Berlin".into(), "target".into()],
            vec![],
            deadline,
        )
        .await
        .unwrap()
    };
    let daemon = async {
        let mut conn = fixture.handshake(vec![Capability::Probe]).await;
        reply_nodes(&mut conn, vec![portal("target", "Berlin")]).await;
        let Frame::Request {
            id,
            request: Request::ProbeNodes { node_ids },
        } = conn.next_frame().await.unwrap()
        else {
            panic!("expected probe")
        };
        assert_eq!(node_ids, [NodeId::new("target")]);
        let result = ProbeResult::measured(node_ids[0].clone(), 91, 1);
        let sample = ProbeResult::measured(node_ids[0].clone(), 12, 2);
        conn.send(Frame::event(1, Event::Probe { result }))
            .await
            .unwrap();
        for response in [
            Response::Accepted,
            Response::Probe { sample },
            Response::Ok { warning: None },
        ] {
            conn.send(Frame::response(id, Outcome::ok(response)))
                .await
                .unwrap();
        }
    };
    let ((_, results), ()) = tokio::join!(measure, daemon);
    assert_eq!(
        results,
        [ProbeResult::measured(NodeId::new("target"), 12, 2)]
    );
}

#[tokio::test]
async fn settings_do_not_wait_indefinitely_for_a_portal_label() {
    use tp_contract::model::SettingsView;

    let fixture = TestDaemon::new("settings-label").await;
    let daemon = async {
        let mut conn = fixture.handshake(vec![]).await;
        let settings = SettingsView {
            selected_node: Some(NodeId::new("saved")),
            ..Default::default()
        };
        reply(
            &mut conn,
            Request::GetSettings,
            Response::Settings(settings),
        )
        .await;
        assert!(matches!(
            conn.next_frame().await.unwrap(),
            tp_contract::protocol::Frame::Request {
                request: Request::ListNodes { source: None },
                ..
            }
        ));
        // Keep the socket open without answering the optional lookup.
        assert!(conn.next_frame().await.is_err());
    };
    let cli = fixture.cli(&["settings", "get"]);
    let (result, ()) = tokio::time::timeout(LABEL_TIMEOUT * 3, async {
        tokio::join!(execute(cli), daemon)
    })
    .await
    .expect("settings stalled on the catalog");
    assert_eq!(result.unwrap(), 0);
}

#[tokio::test]
async fn explicit_subscription_changes_need_no_catalog() {
    use tp_contract::model::SubscriptionId;
    let fixture = TestDaemon::new("direct-sub").await;
    let id = SubscriptionId::new("sub-1");
    for (action, capability, request) in [
        (
            "refresh",
            Capability::SubscriptionFetch,
            Request::RefreshSubscription { id: id.clone() },
        ),
        (
            "delete",
            Capability::PortalDeletion,
            Request::DeleteSubscription { id },
        ),
    ] {
        let cli = fixture.cli(&["subscription", action, "--id", "sub-1"]);
        let daemon = async {
            let mut conn = fixture
                .handshake(vec![capability, Capability::Subscriptions])
                .await;
            reply(&mut conn, request, Response::Ok { warning: None }).await;
            assert!(conn.next_frame().await.is_err());
        };
        let (result, ()) = tokio::join!(execute(cli), daemon);
        result.unwrap();
    }
}

#[tokio::test]
async fn routing_uses_the_reviewed_revision_and_can_turn_off_without_listing() {
    let fixture = TestDaemon::new("tcp-routing").await;
    for enabled in [true, false] {
        let cli = fixture.cli(&[
            "subscription",
            "routing",
            "--id",
            "s1",
            "--tcp",
            if enabled { "on" } else { "off" },
        ]);
        let daemon = async {
            let mut conn = fixture
                .handshake(vec![
                    Capability::SubscriptionTcpRouting,
                    Capability::Subscriptions,
                ])
                .await;
            if enabled {
                let sub = serde_json::from_value(serde_json::json!({
                    "id":"s1","url":"https://example.test","node_count":1,"fetched_at_ms":56,
                    "tcp_routing":{"enabled":false,"portals":1,"direct":["full:example.test"]}
                }))
                .unwrap();
                reply(
                    &mut conn,
                    Request::ListSubscriptions { summary: false },
                    Response::Subscriptions {
                        subscriptions: vec![sub],
                    },
                )
                .await;
            }
            reply(
                &mut conn,
                Request::SetSubscriptionTcpRouting {
                    id: tp_contract::model::SubscriptionId::new("s1"),
                    enabled,
                    fetched_at_ms: if enabled { 56 } else { 0 },
                },
                Response::Ok { warning: None },
            )
            .await;
        };
        let (result, ()) = tokio::join!(execute(cli), daemon);
        result.unwrap();
    }
}
