use super::*;
use crate::ipc::capability_str;
#[cfg(target_os = "macos")]
use crate::ipc::Handshake;
use tp_contract::model::ConnectionView;

#[cfg(target_os = "macos")]
#[test]
fn managed_socket_matches_the_user_temporary_directory() {
    let output = std::process::Command::new("getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .unwrap();
    assert!(output.status.success());
    let directory = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        tp_ipc::service_socket().unwrap(),
        std::path::PathBuf::from(directory.trim_end()).join("dev.bespoke.teleport.sock")
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn managed_socket_errors_explain_how_to_recover() {
    for socket in [
        Err(std::io::Error::other("directory unavailable")),
        Ok(std::env::temp_dir().join(format!("tp-cli-missing-{}.sock", std::process::id()))),
    ] {
        let error = Handshake::Standard(&[])
            .connect_managed(socket)
            .await
            .err()
            .unwrap();
        assert_eq!(error.code, ErrorCode::Io);
        assert!(error.message.contains("Open Teleport"));
        assert!(error.message.contains("--socket"));
    }
}

#[tokio::test]
async fn doctor_checks_components_and_only_lists_nodes_for_older_daemons() {
    let fixture = TestDaemon::new("doctor").await;
    let diagnostics = |xray_available, helper_available| {
        Some(DaemonDiagnostics {
            portal_count: 50_000,
            xray_available,
            helper_available,
        })
    };
    for (info, code) in [
        (diagnostics(true, None), 0),
        (diagnostics(true, Some(false)), 1),
        (diagnostics(false, Some(true)), 1),
        (None, 0),
    ] {
        let daemon = async {
            let legacy = info.is_none();
            let mut conn = fixture.hello(vec![], true, info).await;
            reply(
                &mut conn,
                Request::Status,
                Response::Status(ConnectionView::default()),
            )
            .await;
            if legacy {
                reply_nodes(&mut conn, vec![]).await;
            }
            assert!(conn.next_frame().await.is_err());
        };
        let cli = fixture.cli(&["doctor", "--json"]);
        let (actual, ()) = tokio::join!(execute(cli), daemon);
        assert_eq!(actual.unwrap(), code);
    }
}

#[tokio::test]
async fn unsupported_commands_stop_after_handshake_and_exit_with_two() {
    let fixture = TestDaemon::new("caps").await;
    let commands: &[&[&str]] = &[
        &["connect", "a"],
        &["switch", "b"],
        &["portal", "test", "a"],
        &["subscription", "list"],
        &["subscription", "add", "https://example.com/sub"],
        &["subscription", "refresh", "Personal"],
        &["portal", "add", "vless://a@b:443"],
        &["portal", "delete", "a"],
        &["subscription", "delete", "--id", "sub-1"],
    ];
    for args in commands {
        let cli = fixture.cli(args);
        let handshake = async {
            let mut conn = fixture.handshake(vec![]).await;
            match *args {
                ["connect" | "switch", ..] => {
                    subscribe(&mut conn, &[Topic::State, Topic::Notice]).await
                }
                ["portal", "test", ..] => subscribe(&mut conn, &[Topic::Probe]).await,
                _ => {}
            }
            assert!(
                conn.next_frame().await.is_err(),
                "unexpected command {args:?}"
            );
        };
        let (code, ()) = tokio::join!(run(cli), handshake);
        assert_eq!(code, 2, "expected unsupported capability for {args:?}");
    }
}

#[cfg(not(target_os = "macos"))]
/// A missing `--socket` is a usage error (exit 2), distinct from a connection failure.
#[tokio::test]
async fn missing_socket_is_a_usage_error() {
    assert_eq!(run(parse(&["tp", "status"])).await, 2);
}

#[test]
fn capability_names_match_the_wire_spelling() {
    use Capability::*;
    for capability in [
        ProxyMode,
        TunMode,
        Stats,
        Probe,
        ProbeCache,
        Subscriptions,
        SubscriptionFetch,
        NodeImport,
        PortalDeletion,
        PortalSharing,
    ] {
        assert_eq!(
            serde_json::to_value(capability).unwrap(),
            capability_str(capability)
        );
    }
}

#[tokio::test]
async fn explicit_socket_before_or_after_command_never_falls_back() {
    let path = std::env::temp_dir().join(format!("tp-cli-override-{}.sock", std::process::id()));
    let path = path.to_str().unwrap();
    for args in [
        ["tp", "--socket", path, "status"],
        ["tp", "status", "--socket", path],
    ] {
        let error = execute(parse(&args)).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        assert!(error.message.contains(path));
        assert!(!error.message.contains("Open Teleport"));
        assert_eq!(run(parse(&args)).await, 1);
    }
}
