//! Exercise the real default path and umask without changing the test runner's environment.
use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn fresh_and_upgraded_state_is_private() {
    let root = std::env::temp_dir().join(format!("tp-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let dir = root.join("teleport");
    // Stop at bind after startup, without leaving a daemon running.
    let socket = root.join("occupied");
    fs::write(&socket, "").unwrap();
    let mut daemon = Command::new(env!("CARGO_BIN_EXE_tp-daemon"));
    daemon
        .env("XDG_DATA_HOME", &root)
        .arg("--socket")
        .arg(&socket);
    // SAFETY: umask is async-signal-safe and changes only the child process.
    unsafe {
        daemon.pre_exec(|| {
            libc::umask(0);
            Ok(())
        });
    }
    let mut start = || {
        let output = daemon.output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("not a socket"), "{error}");
    };
    start();
    assert_eq!(mode(&dir), 0o700);

    fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
    let files = [
        ("xray.json", r#"{"password":"synthetic"}"#),
        ("subscriptions.json", "[]"),
        ("imported-nodes.json", "[]"),
        (
            "settings.json",
            r#"{"socks_listen":"127.0.0.1:1080","log_level":"info"}"#,
        ),
        ("subscriptions.json.tmp", "stale-token"),
        ("settings.json.123.4.tmp", "stale-settings"),
    ];
    for (name, data) in files {
        fs::write(dir.join(name), data).unwrap();
        fs::set_permissions(dir.join(name), Permissions::from_mode(0o644)).unwrap();
    }
    let local = dir.join("subscription.txt");
    fs::write(&local, "trojan://synthetic@demo.invalid:443#Demo").unwrap();
    fs::set_permissions(&local, Permissions::from_mode(0o644)).unwrap();
    symlink(&local, dir.join("imported-nodes.json.tmp")).unwrap();
    let unreadable = dir.join("tun-session.json.tmp");
    fs::write(&unreadable, "").unwrap();
    fs::set_permissions(&unreadable, Permissions::from_mode(0o000)).unwrap();
    start();
    assert_eq!(mode(&unreadable), 0);
    assert_eq!(mode(&dir), 0o700);
    for (name, data) in files {
        assert_eq!(mode(&dir.join(name)), 0o600, "{name}");
        assert_eq!(fs::read_to_string(dir.join(name)).unwrap(), data);
    }
    assert_eq!(mode(&local), 0o644);
    fs::remove_dir_all(root).unwrap();
}
