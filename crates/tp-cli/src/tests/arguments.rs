use super::*;
use crate::settings::parse_log_level;
use tp_contract::model::LogLevel;

#[test]
fn rejects_ambiguous_targets_and_invalid_limits() {
    for command in [
        "tp switch",
        "tp connect Berlin --id a",
        "tp portal test Berlin --id a",
        "tp settings set --portal Berlin --selected-node a",
        "tp subscription delete Personal --id sub-1",
        "tp subscription routing Personal --tcp on --revision 56",
        "tp routing approve Personal --revision 56 --policy 1",
        "tp routing approve --id s1 --policy 1",
        "tp routing approve --id s1 --revision 56",
        "tp routing approve --id s1 --revision 56 --policy 0",
        "tp routing off --id s1",
        "tp routing remove example.invalid",
        "tp routing add example.invalid --route allow",
        "tp routing add example.invalid --kind contains --route direct",
        "tp routing add example.invalid --kind exact --include-subdomains --route block",
        "tp routing remove example.invalid --include-subdomains --kind subdomains --route block",
        "tp routing add --kind geoip private",
        "tp portal list --limit 0",
    ] {
        assert!(
            Cli::try_parse_from(command.split_whitespace()).is_err(),
            "{command}"
        );
    }
    parse(&["tp", "portal", "test", "--id", "a", "b"]);
}

#[test]
fn global_options_work_before_and_after_nested_commands() {
    let cli = parse(&[
        "tp",
        "--json",
        "subscription",
        "list",
        "--include-urls",
        "-v",
    ]);
    assert!(cli.options.json && cli.options.verbose);
    assert!(matches!(
        cli.command,
        CliCommand::Subscription(SubscriptionCommand::List { include_urls: true })
    ));
    let cli = parse(&["tp", "daemon", "--json", "logs"]);
    assert!(cli.options.json);
    assert!(matches!(
        cli.command,
        CliCommand::Daemon(DaemonCommand::Logs { lines: 50 })
    ));
}

#[test]
fn log_level_accepts_the_wire_spelling_and_the_xray_spelling() {
    assert_eq!(parse_log_level("warn").expect("warn"), LogLevel::Warn);
    assert_eq!(parse_log_level("warning").expect("warning"), LogLevel::Warn);
    assert!(parse_log_level("loud").is_err());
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
    }
}
