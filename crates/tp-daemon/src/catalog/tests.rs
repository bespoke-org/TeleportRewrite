use super::*;
use std::fs;
use std::sync::Arc;
use tokio::sync::Barrier;

const LINK: &str = "trojan://fake@portal.test:443?security=tls&sni=portal.test#Test";
const URL: &str = "https://example.invalid/feed?group=one";
const FEED: &str = r#"[
    {"outbounds":[{"protocol":"trojan","settings":{"servers":[{"address":"portal.test","port":443}]},
       "streamSettings":{"security":"tls","tlsSettings":{"serverName":"portal.test"}}}]},
    {"outbounds":[{"protocol":"unsupported"}]}
]"#;

async fn shared(dir: &Path) -> Arc<Shared> {
    let config = DaemonConfig {
        socket_path: dir.join("socket"),
        subscription_file: dir.join("local"),
        state_dir: dir.to_owned(),
        xray_bin: dir.join("unused"),
        log_level: LogLevel::Info,
        probe_url: String::new(),
    };
    crate::Daemon::bootstrap_with_helper(config, &dir.join("helper"))
        .await
        .unwrap()
        .shared
}

#[tokio::test]
async fn refresh_must_not_shadow_a_manual_portal() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = shared(dir.path()).await;
    daemon
        .import_nodes(LINK.into(), ImportMode::Normal)
        .await
        .unwrap();
    daemon
        .add_subscription(URL.into(), ImportMode::Migration, async |_| {
            tp_subs::parse(LINK.replace("#Test", "#Another"))
        })
        .await
        .unwrap();
    let path = daemon.config.subscriptions_path();
    let before = fs::read(&path).unwrap();
    let mut catalog = daemon.catalog.lock().await;
    let id = SubscriptionId::new(catalog.subscriptions()[0].id.clone());
    let feed = tp_subs::parse(LINK.replace("fake", "other")).unwrap();
    assert!(catalog.refresh(&id, URL, None, feed, &path).is_err());
    assert_eq!(before, fs::read(&path).unwrap());
}

#[tokio::test]
async fn concurrent_imports_commit_once_and_retry_skips_fetch_after_restart() {
    for mode in [ImportMode::Migration, ImportMode::Setup] {
        check_concurrent_imports(mode).await;
    }
}

async fn check_concurrent_imports(mode: ImportMode) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("subscriptions.json");
    {
        let daemon = shared(dir.path()).await;
        let barrier = Barrier::new(2);
        let import = async || {
            daemon
                .add_subscription(URL.into(), mode, async |_| {
                    assert!(daemon.catalog.try_lock().is_ok(), "fetch held catalog lock");
                    barrier.wait().await;
                    tp_subs::parse(FEED)
                })
                .await
                .unwrap()
        };
        let (a, b) = tokio::join!(import(), import());
        let replies = [a, b];
        assert!(replies
            .iter()
            .any(|r| matches!(r, Response::SubscriptionAlreadyPresent { warning: Some(_) })));
        assert!(replies.iter().any(|r| matches!(
            r,
            Response::SubscriptionAdded {
                warning: Some(_),
                ..
            }
        )));
        assert_eq!(daemon.catalog.lock().await.subscriptions().len(), 1);
        let logs = daemon.tail_logs(20).await;
        assert_eq!(logs.iter().filter(|l| l.level == LogLevel::Warn).count(), 1);
        assert!(logs.iter().all(|l| !l.message.contains("example.invalid")));
    }
    let saved = fs::read(&path).unwrap();
    let daemon = shared(dir.path()).await;
    let result = daemon
        .add_subscription(format!(" {URL}\n"), mode, async |_| {
            panic!("a duplicate must not fetch")
        })
        .await
        .unwrap();
    assert!(matches!(
        result,
        Response::SubscriptionAlreadyPresent { warning: Some(_) }
    ));
    assert_eq!(fs::read(&path).unwrap(), saved);
    let mut catalog = daemon.catalog.lock().await;
    let id = SubscriptionId::new(catalog.subscriptions()[0].id.clone());
    let ambiguous = tp_subs::parse("trojan://fake@portal.test:443").unwrap();
    let migrated = mode == ImportMode::Migration;
    assert_eq!(
        catalog.refresh(&id, URL, None, ambiguous, &path).is_err(),
        migrated
    );
    if migrated {
        assert_eq!(fs::read(&path).unwrap(), saved);
    }
    catalog
        .refresh(&id, URL, None, tp_subs::parse(LINK).unwrap(), &path)
        .unwrap();
    assert_eq!(catalog.subscriptions()[0].migrated, migrated);
    assert!(!catalog.subscriptions()[0].skipped_profiles);
    catalog
        .refresh(&id, URL, None, tp_subs::parse(FEED).unwrap(), &path)
        .unwrap();
    assert!(catalog.subscriptions()[0].skipped_profiles);
}

#[tokio::test]
async fn ordinary_add_allows_duplicates_and_import_matches_the_full_url() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = shared(dir.path()).await;
    for (mode, url) in [
        (ImportMode::Normal, URL),
        (ImportMode::Normal, URL),
        (
            ImportMode::Migration,
            "https://example.invalid/feed?group=two",
        ),
    ] {
        let result = daemon
            .add_subscription(url.into(), mode, async |_| tp_subs::parse(FEED))
            .await
            .unwrap();
        assert!(matches!(
            result,
            Response::SubscriptionAdded {
                warning: Some(_),
                ..
            }
        ));
    }
    let catalog = daemon.catalog.lock().await;
    let records = catalog.subscriptions();
    assert_eq!(records.len(), 3);
    assert_ne!(records[0].id, records[1].id);
    assert!(!records[0].migrated);
    assert!(records[2].migrated);
}

#[tokio::test]
async fn unreadable_catalog_stops_both_migrations_before_fetch_or_write() {
    for filename in ["subscriptions.json", "imported-nodes.json"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(filename);
        fs::write(&path, "[").unwrap();
        let daemon = shared(dir.path()).await;
        let error = daemon
            .add_subscription(URL.into(), ImportMode::Migration, async |_| {
                panic!("cannot verify the catalog")
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        let error = daemon
            .import_nodes(LINK.into(), ImportMode::Migration)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        assert_eq!(fs::read_to_string(path).unwrap(), "[");
    }
}

#[tokio::test]
async fn failed_import_does_not_save_or_return_provider_data() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = shared(dir.path()).await;
    for mode in [ImportMode::Setup, ImportMode::Migration] {
        let error = daemon
            .add_subscription(URL.into(), mode, async |url| {
                Err(bad_request(url).with_detail(serde_json::json!({"head": url})))
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(!error.message.contains("example.invalid"));
        assert!(error.detail.is_none());
        assert!(!daemon.config.subscriptions_path().exists());
    }
}

#[tokio::test]
async fn migration_does_not_shadow_a_manual_selection_saved_during_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = shared(dir.path()).await;
    let original = tp_subs::parse(LINK).unwrap().nodes.remove(0);
    let error = daemon
        .add_subscription(URL.into(), ImportMode::Migration, async |_| {
            daemon.import_nodes(LINK.into(), ImportMode::Normal).await?;
            daemon
                .patch_settings(&tp_contract::model::SettingsPatch {
                    selected_node: Some(original.id.clone()),
                    ..Default::default()
                })
                .await?;
            tp_subs::parse(LINK.replace("fake", "other"))
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(!daemon.config.subscriptions_path().exists());
    drop(daemon);
    let restarted = shared(dir.path()).await;
    assert_eq!(
        restarted.settings.lock().await.selected_node.as_ref(),
        Some(&original.id)
    );
    let catalog = restarted.catalog.lock().await;
    assert!(catalog.get_parsed(&original.id) == Some(&original));
}

#[tokio::test]
async fn ordinary_import_alone_allows_same_id_with_different_transport() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = shared(dir.path()).await;
    daemon
        .import_nodes(LINK.into(), ImportMode::Normal)
        .await
        .unwrap();
    let other = LINK.replace("sni=portal.test", "sni=other.test");
    let saved = fs::read(daemon.config.imported_nodes_path()).unwrap();
    for mode in [ImportMode::Setup, ImportMode::Migration] {
        let error = daemon.import_nodes(other.clone(), mode).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
    }
    let duplicate = Response::NodesImported {
        ids: vec![],
        warning: None,
    };
    assert_eq!(
        daemon
            .import_nodes(LINK.into(), ImportMode::Migration)
            .await
            .unwrap(),
        duplicate
    );
    assert_eq!(
        fs::read(daemon.config.imported_nodes_path()).unwrap(),
        saved
    );
    assert_eq!(
        daemon
            .import_nodes(other.clone(), ImportMode::Normal)
            .await
            .unwrap(),
        duplicate
    );
    daemon
        .add_subscription(URL.into(), ImportMode::Normal, async |_| {
            tp_subs::parse(other)
        })
        .await
        .unwrap();
    // Even an exact manual match is ambiguous when another source disagrees.
    let error = daemon
        .import_nodes(LINK.into(), ImportMode::Migration)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
}

#[tokio::test]
async fn migration_does_not_rebind_a_stale_selection_or_accept_ambiguous_feed_ids() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = shared(dir.path()).await;
    daemon.settings.lock().await.selected_node =
        Some(tp_subs::parse(LINK).unwrap().nodes.remove(0).id);
    let error = daemon
        .import_nodes(LINK.into(), ImportMode::Migration)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    let error = daemon
        .add_subscription(URL.into(), ImportMode::Migration, async |_| {
            tp_subs::parse(LINK)
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    daemon.settings.lock().await.selected_node = None;
    let feed = format!("{LINK}\n{}", LINK.replace("fake", "other"));
    let error = daemon
        .add_subscription(URL.into(), ImportMode::Migration, async |_| {
            tp_subs::parse(feed)
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(!daemon.config.imported_nodes_path().exists());
    assert!(!daemon.config.subscriptions_path().exists());
}

#[tokio::test]
async fn setup_accepts_one_ordinary_link_and_never_switches_or_replaces_it() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = shared(dir.path()).await;
    for payload in [
        URL.to_owned(),
        FEED.to_owned(),
        format!("{LINK}\n{LINK}"),
        "trojan://fake@a.test:443#Home trojan://private@b.test:443".into(),
        "vmess://private!".into(),
    ] {
        let error = daemon
            .import_nodes(payload, ImportMode::Setup)
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert!(!error.message.contains("private"));
        assert!(error.detail.is_none());
    }
    let link = LINK.replace("security=tls", "tls=1");
    let expected = tp_subs::parse(&link).unwrap().nodes;
    for count in [1, 0] {
        let result = daemon
            .import_nodes(link.clone(), ImportMode::Setup)
            .await
            .unwrap();
        assert!(matches!(result, Response::NodesImported { ids, .. } if ids.len() == count));
    }
    assert_eq!(daemon.catalog.lock().await.manual(), expected);
    assert!(daemon.settings.lock().await.selected_node.is_none());
    let error = daemon
        .add_subscription(URL.into(), ImportMode::Setup, async |_| {
            tp_subs::parse(link.replace("fake", "other"))
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(!daemon.config.subscriptions_path().exists());
}

#[tokio::test]
async fn setup_validates_the_subscription_link_before_fetch() {
    let dir = tempfile::tempdir().unwrap();
    let daemon = shared(dir.path()).await;
    for url in [
        LINK.to_owned(),
        format!("{URL}\n{LINK}"),
        format!("{URL}{LINK}"),
    ] {
        assert!(daemon
            .add_subscription(url, ImportMode::Setup, async |_| panic!("unexpected fetch"))
            .await
            .is_err());
    }
}
