use std::process::Command;

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_tp"))
        .args(["--socket", "/invalid/socket"])
        .args(args)
        .output()
        .unwrap()
}

const YAML: &str = "---\nproxies: []\n# test-secret";

#[test]
fn inline_yaml_is_a_payload() {
    let result = run(&["portal", "add", "--json", YAML]);
    assert_eq!(result.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&result.stderr).unwrap();
    assert_eq!(error["code"], "io");
    assert!(!String::from_utf8_lossy(&result.stderr).contains("test-secret"));
    assert!(run(&["portal", "add", "--help"]).status.success());
}

#[test]
fn misplaced_links_and_configs_stay_out_of_diagnostics() {
    let url = "https://example.invalid/test-secret";
    for args in [
        &["portal", "add", "-", YAML][..],
        &["portal", "add", "-", "vless://test-secret@example.invalid"],
        &["subscription", url],
        &[
            "routing",
            "approve",
            "--id",
            url,
            "--revision",
            "56",
            "--policy",
            "1",
        ],
        &["routing", "check", url],
        &["routing", "add", url, "--route", "direct"],
        &[
            "routing", "remove", "--kind", "geoip", url, "--route", "block",
        ],
        &["portal", "test", "--id", url],
        &["portal", "test", "--id", r#" {"password":"test-secret"}"#],
        &["portal", "test", r#"--id=[{"password":"test-secret"}]"#],
        &["subscription", "add", "--timeout-ms", url],
        &[
            "portal",
            "add",
            "--help=vless://test-secret@example.invalid",
        ],
    ] {
        let rejected = run(args);
        assert_eq!(rejected.status.code(), Some(2));
        let error = String::from_utf8_lossy(&rejected.stderr);
        assert!(error.contains("--help") && !error.contains("test-secret"));
    }
    let rejected = Command::new(env!("CARGO_BIN_EXE_tp"))
        .args(["--socket", url, "--json", "status"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&rejected.stderr).contains("test-secret"));
    let rejected = run(&["settings", "set", "--json", "--log-level", url]);
    assert_eq!(rejected.status.code(), Some(1));
    assert!(!String::from_utf8_lossy(&rejected.stderr).contains("test-secret"));
}
