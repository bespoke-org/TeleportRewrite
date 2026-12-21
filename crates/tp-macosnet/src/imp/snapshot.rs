//! Persist, read and clear session snapshots.
//!
//! The snapshot is the record of system changes made for a tunnel, including installed routes and DNS
//! settings. A crash, power loss or forced quit destroys in-memory state. Persisting it lets the next
//! helper undo outstanding changes and restore connectivity.
//!
//! Session snapshots have three special requirements:
//!
//! 1. Write to a temporary file and rename it so recovery sees either the old or new JSON.
//! 2. Report parse errors for existing files. Treating corruption as absence would abandon recovery.
//! 3. Clearing an absent file succeeds. Repeated cleanup needs no racy existence check.
//!
//! The caller supplies the state directory. The helper passes [`super::DEFAULT_STATE_DIR`].

use std::path::{Path, PathBuf};

use tp_contract::error::{ErrorBody, ErrorCode};

use crate::model::Snapshot;

/// Snapshot filename within the supplied state_dir.
pub(crate) const SNAPSHOT_FILE: &str = "helper-session.json";

/// Full path to state_dir/helper-session.json.
fn snapshot_path(state_dir: &Path) -> PathBuf {
    state_dir.join(SNAPSHOT_FILE)
}

/// Wrap I/O errors with ErrorCode::Io and the path that failed.
fn io_error(action: &str, path: &Path, e: std::io::Error) -> ErrorBody {
    ErrorBody::new(
        ErrorCode::Io,
        format!("Failed to {action} {}: {e}", path.display()),
    )
    .with_detail(serde_json::json!({ "path": path.display().to_string() }))
}

/// Atomically replace the recovery record before changing system routes or DNS.
pub(crate) fn save(snap: &Snapshot, state_dir: &Path) -> Result<(), ErrorBody> {
    // Create the directory on first launch and for temporary test locations.
    std::fs::create_dir_all(state_dir)
        .map_err(|e| io_error("create snapshot directory", state_dir, e))?;

    let path = snapshot_path(state_dir);
    let bytes = serde_json::to_vec_pretty(snap)
        .map_err(|e| ErrorBody::new(ErrorCode::Io, format!("Failed to serialize snapshot: {e}")))?;

    // Write a temporary file, restrict permissions, then rename it. Set 0600 before publishing the file to
    // avoid exposing it with wider permissions.
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &bytes).map_err(|e| io_error("write temporary snapshot", &tmp, e))?;
    set_owner_only(&tmp);
    if let Err(e) = std::fs::rename(&tmp, &path) {
        // Best-effort removal of the temporary file after a failed rename.
        let _ = std::fs::remove_file(&tmp);
        return Err(io_error("replace snapshot", &path, e));
    }
    Ok(())
}

/// Read the snapshot.
///
/// An absent file returns Ok(None): there is no stale session. Malformed JSON returns Err because rollback
/// needs to distinguish corruption from absence.
///
/// Snapshot fields use serde defaults to read old snapshots with missing fields, including at first startup
/// after an upgrade.
pub(crate) fn load(state_dir: &Path) -> Result<Option<Snapshot>, ErrorBody> {
    let path = snapshot_path(state_dir);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_error("read snapshot", &path, e)),
    };

    serde_json::from_slice(&bytes).map(Some).map_err(|e| {
        ErrorBody::new(
            ErrorCode::Io,
            format!("Corrupt snapshot: could not parse {} ({e})", path.display()),
        )
        .with_detail(serde_json::json!({ "path": path.display().to_string() }))
    })
}

/// Delete the snapshot. Repeated deletion of an absent file returns Ok(()).
pub(crate) fn clear(state_dir: &Path) -> Result<(), ErrorBody> {
    let path = snapshot_path(state_dir);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_error("delete snapshot", &path, e)),
    }
}

/// Restrict snapshots to owner access (0600) because they contain DNS backups and interface addresses.
///
/// Ignore chmod failure after the bytes have been written. Reporting a save failure could incorrectly stop
/// rollback. The state directory itself is root-only (see [`super::DEFAULT_STATE_DIR`]).
fn set_owner_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Cidr, DnsBackup, InstalledRoute, PhysicalUplink, RouteVia, SessionState};

    /// Use a separate subdirectory per test so parallel tests cannot delete each other's files.
    fn temp_state_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("tp-macosnet-snapshot-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn sample() -> Snapshot {
        Snapshot {
            session_id: "sess-1".into(),
            interface: "utun4".into(),
            state: SessionState::BringingUp,
            addresses: vec![Cidr::parse("198.18.0.1/15").unwrap()],
            installed_routes: vec![InstalledRoute {
                destination: Cidr::parse("192.168.1.0/24").unwrap(),
                via: RouteVia::Gateway {
                    addr: "192.168.1.1".parse().unwrap(),
                },
                replaced: None,
            }],
            pending_routes: vec![InstalledRoute {
                destination: Cidr::parse("0.0.0.0/1").unwrap(),
                via: RouteVia::Interface {
                    name: "utun4".into(),
                },
                replaced: None,
            }],
            dns_servers: vec!["1.1.1.1".into()],
            physical: Some(PhysicalUplink {
                interface: "en0".into(),
                ipv4: None,
                ipv6: None,
            }),
            dns: Some(DnsBackup {
                service: "Wi-Fi".into(),
                servers: vec!["192.168.1.1".into()],
            }),
        }
    }

    /// Two tunnels can request the same half-default route through different interfaces.
    #[test]
    fn occupied_route_reports_a_route_conflict() {
        let error = super::super::install_routes(
            &mut sample(),
            &temp_state_dir("occupied-route"),
            |_, _| {
                Ok(Some(RouteVia::Interface {
                    name: "utun5".into(),
                }))
            },
            |_, _| panic!("the existing route must be left alone"),
        )
        .unwrap_err();
        assert_eq!(error.code, tp_contract::error::ErrorCode::Conflict);
        assert_eq!(error.detail.unwrap()["reason"], "route_conflict");
    }

    #[test]
    fn scoped_default_is_only_owned_when_added_and_is_optional() {
        let dir = temp_state_dir("scoped-default");
        let probe = InstalledRoute {
            destination: Cidr::parse("0.0.0.0/0").unwrap(),
            via: RouteVia::ScopedGateway {
                addr: "192.0.2.1".parse().unwrap(),
                interface: "en0".into(),
            },
            replaced: None,
        };
        for (lookup, fails) in [
            (Ok(Some(probe.via.clone())), false),
            (Err(tp_contract::error::internal("lookup failed")), false),
            (Ok(None), true),
            (Ok(None), false),
        ] {
            let mut snap = sample();
            snap.installed_routes.clear();
            snap.pending_routes.push(probe.clone());
            let mut attempted = false;
            super::super::install_routes(
                &mut snap,
                &dir,
                |_, via| {
                    if via == &probe.via {
                        lookup.clone()
                    } else {
                        Ok(None)
                    }
                },
                |_, via| {
                    if via == &probe.via {
                        attempted = true;
                        assert!(load(&dir)
                            .unwrap()
                            .unwrap()
                            .installed_routes
                            .contains(&probe));
                        if fails {
                            return Err(tp_contract::error::internal("route unavailable"));
                        }
                    }
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(attempted, matches!(lookup, Ok(None)));
            let recorded = load(&dir).unwrap().unwrap().installed_routes;
            assert_eq!(recorded.len(), if attempted && !fails { 2 } else { 1 });
            assert_eq!(recorded.contains(&probe), attempted && !fails);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_first_ipv6_route_cannot_be_retried_as_an_empty_commit() {
        use tp_contract::error::ErrorCode;

        let dir = temp_state_dir("failed-ipv6");
        let mut snap = sample();
        snap.installed_routes.clear();
        snap.dns = None;
        snap.pending_routes[0].destination = Cidr::parse("::/0").unwrap();
        snap.pending_routes[0].via = RouteVia::ScopedGateway {
            addr: "fe80::1".parse().unwrap(),
            interface: "en0".into(),
        };
        let attempt = |snap: &mut Snapshot| {
            super::super::install_routes(
                snap,
                &dir,
                |_, _| Ok(None),
                |_, _| {
                    use std::os::unix::process::ExitStatusExt;
                    let output = std::process::Output {
                        status: std::process::ExitStatus::from_raw(0),
                        stdout: vec![],
                        stderr: b"route: writing to routing socket: File exists".to_vec(),
                    };
                    super::super::checked_output(super::super::tools::ROUTE, output).map(drop)
                },
            )
            .unwrap_err()
            .code
        };
        assert_eq!(attempt(&mut snap), ErrorCode::Io);
        let mut retry = load(&dir).unwrap().unwrap();
        assert!(retry.installed_routes.is_empty());
        assert_eq!(attempt(&mut retry), ErrorCode::Conflict);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// If the second add fails, recovery knows about the first and leaves a pre-existing route alone.
    #[test]
    fn partial_route_installation_records_only_owned_routes() {
        let dir = temp_state_dir("partial-routes");
        let via = RouteVia::Gateway {
            addr: "192.0.2.1".parse().unwrap(),
        };
        let routes =
            ["203.0.113.1/32", "203.0.113.2/32", "203.0.113.3/32"].map(|cidr| InstalledRoute {
                destination: Cidr::parse(cidr).unwrap(),
                via: via.clone(),
                replaced: None,
            });
        let mut snap = Snapshot {
            installed_routes: vec![],
            pending_routes: routes.to_vec(),
            dns: None,
            ..sample()
        };
        let existing =
            |dest: &Cidr, _: &RouteVia| Ok((*dest == routes[0].destination).then(|| via.clone()));
        let mut attempted = Vec::new();
        let result = super::super::install_routes(&mut snap, &dir, existing, |dest, _| {
            assert_eq!(load(&dir).unwrap().unwrap().installed_routes, routes[1..]);
            attempted.push(*dest);
            if *dest == routes[2].destination {
                return Err(tp_contract::error::internal("route add failed"));
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(attempted, [routes[1].destination, routes[2].destination]);
        assert_eq!(load(&dir).unwrap().unwrap().installed_routes, routes[1..2]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rollback_attempts_every_route_and_retries_only_failed_steps() {
        use super::super::rollback_with;
        let dir = temp_state_dir("rollback");
        let mut snap = sample();
        snap.state = SessionState::Up;
        snap.installed_routes.append(&mut snap.pending_routes);
        let routes = snap.installed_routes.clone();
        save(&snap, &dir).unwrap();

        let mut attempted = Vec::new();
        let dns_error = tp_contract::error::internal("DNS restore failed");
        let result = rollback_with(
            snap,
            &dir,
            |_, installed| {
                assert_eq!(installed, ["1.1.1.1"]);
                Err(dns_error.clone())
            },
            |route| {
                attempted.push(route.destination);
                if route == &routes[1] {
                    return Err(tp_contract::error::internal("route delete failed"));
                }
                Ok(())
            },
        );
        assert_eq!(result, Err(dns_error));
        assert_eq!(attempted, [routes[1].destination, routes[0].destination]);
        let remaining = load(&dir).unwrap().unwrap();
        assert_eq!(remaining.state, SessionState::TearingDown);
        assert!(remaining.dns.is_some());
        assert_eq!(remaining.installed_routes, routes[1..]);

        rollback_with(
            remaining,
            &dir,
            |_, installed| {
                assert_eq!(installed, ["1.1.1.1"]);
                Ok(())
            },
            |_| Err(tp_contract::error::internal("still busy")),
        )
        .unwrap_err();
        let remaining = load(&dir).unwrap().unwrap();
        assert!(remaining.dns.is_none());
        rollback_with(
            remaining,
            &dir,
            |_, _| panic!("DNS already restored"),
            |_| Ok(()),
        )
        .unwrap();
        assert!(load(&dir).unwrap().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A restarted helper can roll back a committed session using only its saved identity.
    #[test]
    fn teardown_only_removes_the_matching_snapshot() {
        use tp_contract::model::SessionRef;
        let dir = temp_state_dir("restart");
        let snap = Snapshot {
            state: SessionState::Up,
            installed_routes: vec![],
            pending_routes: vec![],
            dns: None,
            ..sample()
        };
        save(&snap, &dir).unwrap();
        let mut session = SessionRef {
            id: "another-session".into(),
            interface: snap.interface.clone(),
        };
        assert!(!super::super::tun_down_in(&session, &dir).unwrap());
        assert_eq!(load(&dir).unwrap(), Some(snap.clone()));
        session.id = snap.session_id;
        // A persisted Up record alone cannot prove a trial store still exists.
        let repeat = super::super::commit_routes_in(&session, &dir);
        if matches!(option_env!("TP_DNS_TRIAL"), Some("1")) {
            assert!(matches!(repeat, Err(error) if error.code == ErrorCode::Conflict));
        } else {
            assert!(matches!(repeat, Ok(None)));
        }
        assert!(super::super::tun_down_in(&session, &dir).unwrap());
        assert!(load(&dir).unwrap().is_none());
        assert!(!super::super::tun_down_in(&session, &dir).unwrap()); // Previous acknowledgment may have been lost.
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_then_load_roundtrips_and_locks_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_state_dir("roundtrip");
        let snap = sample();

        save(&snap, &dir).expect("save should succeed");
        let back = load(&dir)
            .expect("load should succeed")
            .expect("snapshot should exist");
        assert_eq!(back, snap, "snapshot must round-trip unchanged");

        let mode = std::fs::metadata(snapshot_path(&dir))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "snapshot permissions must be owner-only");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_missing_file_is_none() {
        let dir = temp_state_dir("missing");
        assert_eq!(load(&dir).expect("absence is not an error"), None);
    }

    #[test]
    fn load_corrupt_file_is_an_error_not_none() {
        let dir = temp_state_dir("corrupt");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(snapshot_path(&dir), b"{ this is not json").unwrap();

        let err = load(&dir).expect_err("a corrupt snapshot must not become None");
        assert_eq!(err.code, ErrorCode::Io);
        assert!(
            err.message.contains("Corrupt snapshot"),
            "message must identify a corrupt snapshot: {}",
            err.message
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Older snapshots may omit addresses, pending_routes and dns_servers. Serde defaults must allow
    /// recovery after upgrade.
    #[test]
    fn an_old_snapshot_without_defaulted_fields_still_loads() {
        let dir = temp_state_dir("old-fields");
        std::fs::create_dir_all(&dir).unwrap();
        let old = serde_json::json!({
            "session_id": "s-old",
            "interface": "utun4",
            "state": "up"
        });
        std::fs::write(
            snapshot_path(&dir),
            serde_json::to_vec_pretty(&old).unwrap(),
        )
        .unwrap();

        let back = load(&dir)
            .expect("old snapshot must be readable")
            .expect("existing file should contain a snapshot");
        assert_eq!(back.session_id, "s-old");
        assert_eq!(back.state, SessionState::Up);
        assert!(back.addresses.is_empty());
        assert!(back.installed_routes.is_empty());
        assert!(back.pending_routes.is_empty());
        assert!(back.dns_servers.is_empty());
        assert!(back.physical.is_none());
        assert!(back.dns.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clear_is_idempotent() {
        let dir = temp_state_dir("clear");
        // Clearing a snapshot that never existed succeeds.
        clear(&dir).expect("clear should succeed in an empty directory");

        save(&sample(), &dir).expect("save should succeed");
        clear(&dir).expect("clear should succeed");
        assert_eq!(load(&dir).unwrap(), None);
        // A second clear also succeeds.
        clear(&dir).expect("repeated clear should succeed");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
