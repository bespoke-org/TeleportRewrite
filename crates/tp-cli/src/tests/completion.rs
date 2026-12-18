use super::*;
use crate::completion;
use tp_contract::model::SubscriptionId;

#[tokio::test]
async fn tab_reads_only_the_requested_catalog_and_never_uses_saved_links() {
    use tp_contract::model::{NodeSource, SubscriptionView};
    let dir = std::env::temp_dir().join(format!("tp-tab-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = tp_ipc::Server::bind(&dir.join("s")).await.unwrap();
    let sub: SubscriptionView = serde_json::from_value(serde_json::json!({
        "id": "sub-1", "profile_title": "My Network", "node_count": 1,
        "url": "https://example.invalid/private"
    }))
    .unwrap();
    let mut local = sub.clone();
    local.id = SubscriptionId::new("local");
    let mut subscribed = portal("b", "🇯🇵 東京");
    subscribed.source = Some(NodeSource::Subscription { id: sub.id.clone() });
    let manual = portal("a", "New York");
    let nodes = vec![
        manual.clone(),
        subscribed,
        portal("c", "New York"),
        portal("d", "Bad\nname"),
        portal("e", "--help"),
        portal("f", "https://example.invalid/secret"),
    ];
    let query = |args: &[&str]| {
        let mut words = vec![
            "tp".into(),
            format!("--socket={}", server.path().display()).into(),
        ];
        words.extend(args.iter().map(std::ffi::OsString::from));
        tokio::task::spawn_blocking(move || completion::candidates(words).unwrap())
    };
    let subscriptions = || {
        (
            Request::ListSubscriptions,
            Response::Subscriptions {
                subscriptions: vec![sub.clone(), local.clone()],
            },
        )
    };
    let portals = || {
        (
            Request::ListNodes { source: None },
            Response::Nodes {
                nodes: nodes.clone(),
            },
        )
    };
    let cases: &[(&[&str], _, &[&str])] = &[
        (&["connect", ""], vec![portals()], &["New York", "🇯🇵 東京"]),
        (&["switch", "🇯🇵"], vec![portals()], &["🇯🇵 東京"]),
        (&["portal", "show", "New "], vec![portals()], &["New York"]),
        (
            &["portal", "test", "--id", "a", "b"],
            vec![portals()],
            &["b"],
        ),
        (
            &["portal", "delete", ""],
            vec![(
                Request::ListNodes {
                    source: Some(NodeSource::Manual),
                },
                Response::Nodes {
                    nodes: vec![manual],
                },
            )],
            &["a"],
        ),
        (
            &["portal", "list", "--protocol", ""],
            vec![portals()],
            &["vless"],
        ),
        (
            &["portal", "search", "old", "--source", ""],
            vec![portals(), subscriptions()],
            &["Standalone", "My Network"],
        ),
        (
            &["settings", "set", "--portal", "N"],
            vec![portals()],
            &["New York"],
        ),
        (
            &["settings", "set", "--selected-node", "a"],
            vec![portals()],
            &["a"],
        ),
        (
            &["subscription", "show", ""],
            vec![subscriptions()],
            &["My Network", "Local file"],
        ),
        (
            &["subscription", "delete", "--id", ""],
            vec![subscriptions()],
            &["sub-1"],
        ),
        (
            &["subscription", "refresh", ""],
            vec![subscriptions()],
            &["My Network"],
        ),
    ];
    for (args, requests, expected) in cases {
        let daemon = async {
            let mut conn = handshake(&server, vec![Capability::Subscriptions]).await;
            for (request, response) in requests {
                reply(&mut conn, request.clone(), response.clone()).await;
            }
            assert!(conn.next_frame().await.is_err());
        };
        let (values, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(query(args), daemon)
        })
        .await
        .expect("completion stalled");
        assert_eq!(values.unwrap(), *expected, "{args:?}");
    }
    // A listening daemon which never answers hello must not freeze the shell.
    let pending = query(&["connect", "N"]);
    let _silent = server.accept().await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap()
        .is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}
