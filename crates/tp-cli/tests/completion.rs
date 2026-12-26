use std::io::Write;
use std::process::{Command, Stdio};

const TP: &str = env!("CARGO_BIN_EXE_tp");

#[test]
fn generation_is_offline_and_only_writes_a_shell_adapter() {
    for (shell, registration) in [
        ("zsh", "#compdef tp"),
        ("bash", "complete -F _tp tp"),
        ("fish", "complete -c tp"),
    ] {
        let result = Command::new(TP)
            .args([
                "--socket",
                "/invalid/socket",
                "completion",
                "generate",
                shell,
            ])
            .output()
            .unwrap();
        assert!(result.status.success() && result.stderr.is_empty());
        let script = String::from_utf8(result.stdout).unwrap();
        assert!(script.contains(registration) && script.contains("tp completion candidates"));
        assert!(!script.contains("/invalid/socket"));
    }
    for action in ["install", "uninstall", "generate unknown"] {
        let output = Command::new(TP)
            .arg("completion")
            .args(action.split_whitespace())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2));
    }
}

fn complete(args: &[&str]) -> Vec<String> {
    let mut child = Command::new(TP)
        .args(["completion", "candidates"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for word in ["tp", "--socket", "/invalid/socket"].iter().chain(args) {
        write!(stdin, "{word}\0").unwrap();
    }
    drop(stdin);
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success() && result.stderr.is_empty());
    String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

#[test]
fn command_tree_and_flags_work_without_a_daemon() {
    assert_eq!(complete(&["por"]), ["portal"]);
    assert_eq!(complete(&["portal", "s"]), ["search", "show"]);
    assert_eq!(
        complete(&["portal", "list", "--sort", ""]),
        ["name", "latency"]
    );
    assert_eq!(
        complete(&["portal", "list", "--sort=l"]),
        ["--sort=latency"]
    );
    assert_eq!(
        complete(&["settings", "set", "--log-level", "d"]),
        ["debug"]
    );
    assert_eq!(
        complete(&["completion", "generate", ""]),
        ["zsh", "bash", "fish"]
    );
    assert_eq!(
        complete(&["routing", "add", "--kind", ""]),
        ["exact", "subdomains", "geosite", "geoip", "ip", "cidr"]
    );
    assert_eq!(
        complete(&["routing", "remove", "--kind=geo"]),
        ["--kind=geosite", "--kind=geoip"]
    );
    assert_eq!(complete(&["connect", "--i"]), ["--id"]);
    assert!(complete(&["connect", "Berlin"]).is_empty());
    assert!(complete(&["subscription", "refresh", "X"]).is_empty());
    assert!(complete(&["completion", "cand"]).is_empty());
}

#[test]
fn bash_completes_open_quotes_and_both_readline_word_break_formats() {
    let dir = std::path::Path::new(TP).parent().unwrap();
    let script = r#"
        set -eu
        source /dev/stdin <<<"$(tp completion generate bash)"
        check() {
            local expected=$1
            shift
            COMP_WORDS=(tp --socket /invalid/socket portal list "$@")
            COMP_CWORD=$((${#COMP_WORDS[@]} - 1))
            _tp
            [[ ${#COMPREPLY[@]} == 1 && ${COMPREPLY[0]} == "$expected" ]]
        }
        check 'latency"' --sort '"lat'
        check "latency'" --sort "'lat"
        check latency --sort=lat
        check latency --sort = lat
    "#;
    let result = Command::new("/bin/bash")
        .args(["--noprofile", "--norc", "-c", script])
        .env("PATH", dir)
        .env_remove("BASH_ENV")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
