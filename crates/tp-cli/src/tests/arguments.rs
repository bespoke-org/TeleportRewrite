use super::*;
use crate::{args::DEFAULT_TIMEOUT_MS, settings::parse_log_level};
use std::path::Path;
use tp_contract::model::LogLevel;

#[test]
fn every_documented_subcommand_parses() {
    parse(&["tp", "daemon", "info"]);
    parse(&["tp", "daemon", "events"]);
    assert!(matches!(
        parse(&["tp", "daemon", "logs"]).command,
        CliCommand::Daemon(DaemonCommand::Logs { lines: 50 })
    ));
    parse(&["tp", "daemon", "logs", "50"]);
    assert!(parse(&["tp", "portal", "list", "-v"]).verbose);
    assert!(Cli::try_parse_from([
        "tp",
        "settings",
        "set",
        "--portal",
        "Berlin",
        "--selected-node",
        "abc"
    ])
    .is_err());
    for args in [
        ["tp", "--json", "subscription", "list", "--include-urls"],
        ["tp", "subscription", "list", "--include-urls", "--json"],
    ] {
        let cli = parse(&args);
        assert!(
            cli.json
                && matches!(
                    cli.command,
                    CliCommand::Subscription(SubscriptionCommand::List { include_urls: true })
                )
        );
    }
    parse(&["tp", "status"]);
    parse(&["tp", "doctor", "--json"]);
    parse(&["tp", "portal", "show", "Berlin"]);
    parse(&[
        "tp",
        "portal",
        "search",
        "🇩🇪",
        "--protocol",
        "VLESS",
        "--sort",
        "latency",
        "--limit",
        "3",
    ]);
    assert!(Cli::try_parse_from(["tp", "portal", "list", "--limit", "0"]).is_err());
    for command in ["show", "refresh", "delete"] {
        parse(&["tp", "subscription", command, "Personal"]);
        parse(&["tp", "subscription", command, "--id", "sub-1"]);
        assert!(
            Cli::try_parse_from(["tp", "subscription", command, "Personal", "--id", "sub-1"])
                .is_err()
        );
    }
    parse(&["tp", "connect", "node-1"]);
    parse(&["tp", "disconnect"]);
    parse(&["tp", "switch", "node-2"]);
    parse(&["tp", "settings", "get"]);
    parse(&["tp", "settings", "set", "--log-level", "debug"]);
    parse(&["tp", "subscription", "list"]);
    parse(&["tp", "subscription", "add", "https://example.invalid/sub"]);
    parse(&["tp", "subscription", "add", "-"]);
    parse(&["tp", "subscription", "refresh", "sub-1"]);
    parse(&["tp", "subscription", "delete", "sub-1"]);
    parse(&["tp", "portal", "list"]);
    parse(&["tp", "portal", "add", "vless://a@b:443"]);
    parse(&["tp", "portal", "add", "-"]);
    parse(&["tp", "portal", "delete", "node-1"]);
    parse(&["tp", "portal", "test", "a", "b"]);
}

#[test]
fn diagnostics_require_the_daemon_group() {
    for args in [
        &["tp", "info"][..],
        &["tp", "events"],
        &["tp", "logs", "50"],
    ] {
        assert!(Cli::try_parse_from(args).is_err());
    }
    let cli = parse(&["tp", "daemon", "--json", "logs", "50"]);
    assert!(cli.json);
    assert!(matches!(
        cli.command,
        CliCommand::Daemon(DaemonCommand::Logs { lines: 50 })
    ));
}

#[test]
fn global_options_work_across_command_groups() {
    for args in [
        ["tp", "portal", "list", "--json", "--verbose"],
        ["tp", "--json", "portal", "list", "--verbose"],
        ["tp", "--verbose", "portal", "list", "--json"],
    ] {
        let cli = parse(&args);
        assert!(cli.json && cli.verbose);
    }
    let cli = parse(&["tp", "--socket", "/tmp/x.sock", "portal", "--json", "list"]);
    assert_eq!(cli.socket.as_deref(), Some(Path::new("/tmp/x.sock")));
    assert!(cli.json);
    assert_eq!(cli.timeout_ms, DEFAULT_TIMEOUT_MS);
    assert!(matches!(
        cli.command,
        CliCommand::Portal(PortalCommand::List(_))
    ));
}

#[test]
fn log_level_accepts_the_wire_spelling_and_the_xray_spelling() {
    assert_eq!(parse_log_level("warn").expect("warn"), LogLevel::Warn);
    assert_eq!(parse_log_level("warning").expect("warning"), LogLevel::Warn);
    assert!(parse_log_level("loud").is_err());
}

#[test]
fn read_payload_passes_literal_through_and_only_dash_means_stdin() {
    let mut payload = String::from("vless://a@b:443");
    read_payload(&mut payload).unwrap();
    assert_eq!(payload, "vless://a@b:443");
}

#[tokio::test]
async fn local_input_errors_take_precedence_over_a_missing_socket() {
    let path = std::env::temp_dir().join(format!("tp-cli-missing-{}.sock", std::process::id()));
    for args in [
        &["subscription", "list", "--include-urls"][..],
        &["settings", "set"][..],
        &["settings", "set", "--log-level", "loud"],
        &["portal", "test"],
    ] {
        let args = [&["tp", "--socket", path.to_str().unwrap()][..], args].concat();
        assert_eq!(
            execute(parse(&args)).await.unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(run(parse(&args)).await, 1);
    }
}
