use std::process::Command;

#[test]
fn inline_yaml_is_a_payload_and_never_part_of_a_usage_error() {
    let yaml = "---\nproxies: []\n# test-secret";
    let add = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tp"))
            .args(["--socket", "/invalid/socket", "portal", "add"])
            .args(args)
            .output()
            .unwrap()
    };

    let result = add(&["--json", yaml]);
    assert_eq!(result.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&result.stderr).unwrap();
    assert_eq!(error["code"], "io");
    assert!(!String::from_utf8_lossy(&result.stderr).contains("test-secret"));
    assert!(add(&["--help"]).status.success());

    for extra in [yaml, "vless://test-secret@example.invalid"] {
        let rejected = add(&["-", extra]);
        assert_eq!(rejected.status.code(), Some(2));
        assert!(!String::from_utf8_lossy(&rejected.stderr).contains("test-secret"));
    }
}
