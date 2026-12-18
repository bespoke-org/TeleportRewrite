use super::*;
use crate::ipc::capability_str;
#[cfg(target_os = "macos")]
use crate::ipc::connect_managed;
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
        PathBuf::from(directory.trim_end()).join("dev.bespoke.teleport.sock")
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn managed_socket_errors_explain_how_to_recover() {
    for socket in [
        Err(std::io::Error::other("directory unavailable")),
        Ok(std::env::temp_dir().join(format!("tp-cli-missing-{}.sock", std::process::id()))),
    ] {
        let error = connect_managed(socket, &[]).await.err().unwrap();
        assert_eq!(error.code, ErrorCode::Io);
        assert!(error.message.contains("Open Teleport"));
        assert!(error.message.contains("--socket"));
    }
}

#[tokio::test]
async fn doctor_requests_only_diagnostics_and_status_and_reports_component_failures() {
    use tp_contract::model::{DaemonDiagnostics, DaemonHello};
    let dir = std::env::temp_dir().join(format!("tp-cli-doctor-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
    for (xray_available, helper_available, code) in [
        (true, None, 0),
        (true, Some(false), 1),
        (false, Some(true), 1),
    ] {
        let daemon = async {
            let mut conn = server.accept().await.unwrap();
            reply(
                &mut conn,
                Request::Hello {
                    client_version: CLIENT_VERSION.into(),
                    protocol_version: tp_contract::PROTOCOL_VERSION,
                    diagnostics: true,
                },
                Response::Hello(DaemonHello {
                    daemon_version: "test".into(),
                    protocol_version: tp_contract::PROTOCOL_VERSION,
                    capabilities: vec![],
                    pid: 1,
                    started_at_ms: 1,
                    diagnostics: Some(DaemonDiagnostics {
                        portal_count: 50000,
                        xray_available,
                        helper_available,
                    }),
                }),
            )
            .await;
            reply(
                &mut conn,
                Request::Status,
                Response::Status(ConnectionView::default()),
            )
            .await;
            assert!(conn.next_frame().await.is_err());
        };
        let cli = parse(&[
            "tp",
            "--socket",
            server.path().to_str().unwrap(),
            "doctor",
            "--json",
        ]);
        let (actual, ()) = tokio::join!(execute(cli), daemon);
        assert_eq!(actual.unwrap(), code);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn unsupported_commands_stop_after_handshake_and_exit_with_two() {
    let dir = std::env::temp_dir().join(format!("tp-cli-caps-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
    let commands: &[&[&str]] = &[
        &["tp", "connect", "a"],
        &["tp", "switch", "b"],
        &["tp", "portal", "test", "a"],
        &["tp", "subscription", "list"],
        &["tp", "subscription", "add", "https://example.com/sub"],
        &["tp", "subscription", "refresh", "sub-1"],
        &["tp", "portal", "add", "vless://a@b:443"],
        &["tp", "portal", "delete", "a"],
        &["tp", "subscription", "delete", "sub-1"],
    ];
    for args in commands {
        let mut cli = parse(args);
        cli.socket = Some(dir.join("missing.sock"));
        assert_eq!(run(cli).await, 1, "expected I/O failure for {args:?}");

        let mut cli = parse(args);
        cli.socket = Some(server.path().to_owned());
        let handshake = async {
            let mut conn = handshake(&server, vec![]).await;
            if matches!(
                *args,
                ["tp", "connect" | "switch", ..] | ["tp", "portal", "test", ..]
            ) {
                subscription(&mut conn).await;
            }
            assert!(
                conn.next_frame().await.is_err(),
                "unexpected command {args:?}"
            );
        };
        let (code, ()) = tokio::join!(run(cli), handshake);
        assert_eq!(code, 2, "expected unsupported capability for {args:?}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(not(target_os = "macos"))]
/// A missing `--socket` is a usage error (exit 2), distinct from a connection failure.
#[tokio::test]
async fn missing_socket_is_a_usage_error() {
    assert_eq!(run(parse(&["tp", "status"])).await, 2);
    let add = parse(&["tp", "subscription", "add", "https://example.com/sub"]);
    assert_eq!(run(add).await, 2);
    let refresh = parse(&["tp", "subscription", "refresh", "sub-1"]);
    assert_eq!(run(refresh).await, 2);
}

#[test]
fn capability_names_match_the_wire_spelling() {
    assert_eq!(
        capability_str(Capability::SubscriptionFetch),
        "subscription_fetch"
    );
    assert_eq!(capability_str(Capability::Subscriptions), "subscriptions");
    assert_eq!(capability_str(Capability::NodeImport), "node_import");
    assert_eq!(capability_str(Capability::ProxyMode), "proxy_mode");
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
