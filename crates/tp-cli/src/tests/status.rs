use super::*;
use tp_contract::error::conflict;
use tp_contract::model::{ConnectionView, ProbeResult, RunMode, Stage};

#[test]
fn status_separates_saved_portals_from_sessions_and_recovery() {
    use tp_contract::model::{ConnectPhase, StatsView};
    let mut node = portal("abc", "Berlin");
    node.probe = Some(ProbeResult::measured(node.id.clone(), 42, 1));
    let p = portals::StatusPortal {
        node,
        label: "Berlin".into(),
        source: "Personal".into(),
    };
    let render =
        |view: &ConnectionView, verbose| output::status(view, Some(&p), verbose, false, 4_980_001);
    let mut view = ConnectionView::default();
    assert_eq!(
        render(&view, false),
        "○ Disconnected\n  Next connection: Berlin · Personal\n"
    );
    let json = portals::status_json(&view, Some(&p), 0);
    assert_eq!(json["next_portal"]["name"], "Berlin");
    assert!(json.get("portal").is_none());
    assert!(output::status(&view, None, false, false, 0).contains("tp portal list"));
    view.last_error = Some(conflict("Tunnel failed\nagain"));
    let failed = render(&view, false);
    assert!(failed.contains("Tunnel failed�again"));
    assert!(failed.contains("tp daemon logs 20") && !failed.contains("conflict"));
    assert!(render(&view, true).contains("conflict"));

    let mut view = ConnectionView {
        stage: Stage::Connected,
        mode: Some(RunMode::Tun),
        node_id: Some(p.node.id.clone()),
        connected_since_ms: Some(1),
        ..Default::default()
    };
    let text = render(&view, false);
    assert_eq!(
        text,
        "● Connected to Berlin for 1h 23m\n  VLESS · Personal\n"
    );
    assert!(output::status(&view, None, false, false, 0).contains("Portal ID  abc"));
    assert!(output::status(&view, None, false, true, 0).starts_with("\x1b[32m●\x1b[0m"));
    view.datapath.pid = Some(42);
    view.datapath.version = Some("Xray 1.0\nextra".into());
    view.stats = Some(StatsView {
        uplink_bytes: 0,
        downlink_bytes: 1_240_000_000,
        sampled_at_ms: 2,
    });
    assert_eq!(render(&view, false), text);
    let json = portals::status_json(&view, Some(&p), 4_980_001);
    assert_eq!(json["stage"], "connected");
    assert_eq!(json["node_id"], "abc");
    assert_eq!(json["portal"]["source"], "Personal");
    assert_eq!(json["duration_seconds"], 4980);
    assert_eq!(json["latency_ms"], 42);
    assert_eq!(json["latency_tested_at_ms"], 1);
    let details = render(&view, true);
    for value in [
        "TUN",
        "abc.example.invalid:443",
        "Portal ID  abc",
        "Xray 1.0",
        "Xray PID   42",
        "42 ms (cached)",
        "1.24 GB",
        "0 B",
    ] {
        assert!(details.contains(value), "{details}");
    }
    assert!(!details.contains("extra"));
    view.phase = Some(ConnectPhase::CommittingRoutes);
    for (stage, message) in [
        (Stage::Connecting, "Configuring network routes"),
        (Stage::Reconnecting, "Traffic may bypass"),
        (Stage::WaitingForNetwork, "reconnect automatically"),
        (Stage::Disconnecting, "Disconnecting"),
    ] {
        view.stage = stage;
        let json = portals::status_json(&view, Some(&p), 0);
        assert_eq!(json["target_portal"]["id"], "abc");
        assert!(json.get("portal").is_none() && json.get("duration_seconds").is_none());
        let text = render(&view, false);
        assert!(text.starts_with("◌ ") && text.contains(message));
        assert!(text.contains("Berlin"));
        assert!(
            !text.contains("1h 23m") && !text.contains("Download") && !text.contains("Latency")
        );
    }
}

#[tokio::test]
async fn quiet_status_only_reads_the_stage_and_distinguishes_unavailable() {
    let dir = std::env::temp_dir().join(format!("tp-cli-quiet-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
    for (stage, expected) in [
        (Stage::Connected, 0),
        (Stage::Connecting, 1),
        (Stage::Disconnecting, 1),
        (Stage::Disconnected, 1),
        (Stage::Reconnecting, 1),
        (Stage::WaitingForNetwork, 1),
    ] {
        let daemon = async {
            let mut conn = handshake(&server, vec![Capability::ProbeCache]).await;
            reply(
                &mut conn,
                Request::Status,
                Response::Status(ConnectionView {
                    stage,
                    node_id: Some(NodeId::new("abc")),
                    ..Default::default()
                }),
            )
            .await;
            assert!(conn.next_frame().await.is_err());
        };
        let mut cli = parse(&["tp", "--json", "status", "-q", "--verbose"]);
        cli.socket = Some(server.path().to_owned());
        let (code, ()) = tokio::join!(run(cli), daemon);
        assert_eq!(code, expected);
    }
    let mut cli = parse(&["tp", "status", "--quiet"]);
    cli.socket = Some(dir.join("missing.sock"));
    assert_eq!(run(cli).await, 2);
    let mut cli = parse(&["tp", "status", "--quiet", "--timeout-ms", "20"]);
    cli.socket = Some(server.path().to_owned());
    assert_eq!(run(cli).await, 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn confirmations_and_tests_show_the_result_before_diagnostics() {
    let nodes = [portal("a", "Berlin"), portal("b", "Tokyo")];
    let view = ConnectionView {
        stage: Stage::Connected,
        node_id: Some(nodes[0].id.clone()),
        connected_since_ms: Some(0),
        ..Default::default()
    };
    assert_eq!(
        output::confirmation(&view, &nodes, false),
        "Connected to Berlin\n"
    );
    assert!(output::confirmation(&view, &nodes, true).contains("a.example.invalid:443"));
    let probes = [
        ProbeResult::measured(nodes[0].id.clone(), 42, 1),
        ProbeResult::failed(nodes[1].id.clone(), internal("Timed out\nagain"), 1),
    ];
    assert_eq!(
        output::probe_results(&nodes, &probes[..1], false, 80),
        "Berlin · 42 ms\n"
    );
    let text = output::probe_results(&nodes, &probes, true, 80);
    assert!(text.contains("Failed [internal] · Timed out�again"));
    assert_eq!(text.lines().count(), 3);
}
