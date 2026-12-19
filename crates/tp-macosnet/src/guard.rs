//! The guard outlives utun, Xray and both services. /var/run, like PF, resets at boot.
//! Never reload the main ruleset, flush existing states or disable PF globally.

#[cfg(any(test, target_os = "macos"))]
use tp_contract::error::conflict;
use tp_contract::error::ErrorBody;
#[cfg(any(test, target_os = "macos"))]
use tp_contract::model::PeerTransport;
use tp_contract::model::TunnelPeer;

#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(not(target_os = "macos"))]
mod stub {
    use super::*;
    fn unsupported() -> ErrorBody {
        tp_contract::error::unsupported("Kill switch requires macOS")
    }

    pub fn protect(_: &str, _: &str, _: &[TunnelPeer]) -> Result<String, ErrorBody> {
        Err(unsupported())
    }
    pub fn verify(_: &str) -> Result<(), ErrorBody> {
        Err(unsupported())
    }
    pub fn check(_: &str) -> Result<bool, ErrorBody> {
        Err(unsupported())
    }
    pub fn release(_: &str) -> Result<(), ErrorBody> {
        Err(unsupported())
    }
}
#[cfg(not(target_os = "macos"))]
pub use stub::*;

#[cfg(any(test, target_os = "macos"))]
fn rules(tunnel: Option<(&str, &[TunnelPeer])>) -> Result<String, ErrorBody> {
    use std::fmt::Write;
    let mut policy = String::from(
        "pass out quick on lo0 all no state label \"teleport-pass\"\n\
         pass out quick inet proto udp from any port 68 to any port 67 no state label \"teleport-pass\"\n\
         pass out quick inet6 proto udp from any port 546 to any port 547 no state label \"teleport-pass\"\n\
         pass out quick inet6 proto ipv6-icmp icmp6-type { routersol, neighbrsol, neighbradv } no state label \"teleport-pass\"\n",
    );
    if let Some((interface, peers)) = tunnel {
        if !interface.strip_prefix("utun").is_some_and(|n| {
            !n.is_empty() && n.len() <= 10 && n.bytes().all(|b| b.is_ascii_digit())
        }) {
            return Err(conflict("Invalid kill switch tunnel"));
        }
        TunnelPeer::validate(peers)?;
        writeln!(
            policy,
            "pass out quick on {interface} all no state label \"teleport-pass\""
        )
        .unwrap();
        for peer in peers {
            let ip = peer.address.ip();
            let protocol = match peer.transport {
                PeerTransport::Tcp => "tcp",
                PeerTransport::Udp => "udp",
                PeerTransport::Both => "{ tcp, udp }",
            };
            writeln!(
                policy,
                "pass out quick proto {protocol} from any to {ip} port {} no state label \"teleport-pass\"",
                peer.address.port()
            )
            .unwrap();
        }
    }
    policy.push_str("block drop out quick all label \"teleport-block\"\n");
    Ok(policy)
}

#[cfg(any(test, target_os = "macos"))]
fn default_filter(root: &str) -> bool {
    let mut lines = root.trim().lines();
    let mut first = lines.next();
    if first == Some(r#"scrub-anchor "com.apple/*" all fragment reassemble"#) {
        first = lines.next();
    }
    first == Some(r#"anchor "com.apple/*" all"#) && lines.next().is_none()
}

// A saved owner alone does not establish that the current rules are ours.
#[cfg(any(test, target_os = "macos"))]
fn owned_rules(installed: &str) -> bool {
    let mut lines = installed.trim().lines();
    lines.next_back() == Some(r#"block drop out quick all label "teleport-block""#)
        && lines.all(|line| {
            line.starts_with("pass out quick ") && line.ends_with(r#"label "teleport-pass""#)
        })
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::process::{Command, Stdio};

    const ANCHOR: &str = "com.apple/000.Teleport";
    const RECORD: &str = "/var/run/teleport-kill-switch";

    fn failure() -> ErrorBody {
        conflict("Could not verify the macOS kill switch. Check the packet filter configuration.")
    }

    fn pf(args: &[&str], input: Option<&str>) -> Result<String, ErrorBody> {
        // pfctl is the system tool for acquiring and releasing a PF enable reference.
        // Its diagnostics can contain peer addresses. Never forward them to clients or logs.
        let mut child = Command::new("/sbin/pfctl")
            .args(args)
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| failure())?;
        let sent = child
            .stdin
            .take()
            .unwrap()
            .write_all(input.unwrap_or_default().as_bytes());
        let output = child.wait_with_output().map_err(|_| failure())?;
        if sent.is_err() || !output.status.success() {
            return Err(failure());
        }
        let mut result = String::from_utf8_lossy(&output.stdout).into_owned();
        if args == ["-E"] {
            result.push_str(&String::from_utf8_lossy(&output.stderr));
        }
        Ok(result)
    }

    fn record() -> Result<Option<(String, u64)>, ErrorBody> {
        match fs::read_to_string(RECORD) {
            Ok(data) => serde_json::from_str(&data).map(Some).map_err(|_| failure()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(failure()),
        }
    }

    fn token_for(owner: Option<&str>) -> Result<Option<u64>, ErrorBody> {
        match record()? {
            Some((current, token)) if Some(current.as_str()) == owner => Ok(Some(token)),
            Some(_) => Err(conflict("Another session owns the kill switch")),
            None => Ok(None),
        }
    }

    pub fn check_owner(owner: Option<&str>) -> Result<(), ErrorBody> {
        token_for(owner).map(|_| ())
    }

    fn anchors() -> Result<Vec<String>, ErrorBody> {
        Ok(pf(&["-a", "com.apple", "-s", "Anchors"], None)?
            .split_whitespace()
            .map(|s| s.strip_prefix("com.apple/").unwrap_or(s).to_owned())
            .collect())
    }

    fn occupied() -> Result<bool, ErrorBody> {
        if !anchors()?.iter().any(|a| a == "000.Teleport") {
            return Ok(false);
        }
        let installed = pf(&["-a", ANCHOR, "-sr"], None)?;
        if installed.trim().is_empty() {
            return Ok(false);
        }
        if !owned_rules(&installed) {
            return Err(failure());
        }
        Ok(true)
    }

    fn preflight() -> Result<(), ErrorBody> {
        // A pre-existing state can bypass a new rule. Refuse incompatible configurations
        // instead of killing unrelated connections or rewriting someone else's firewall.
        let root = pf(&["-sr"], None)?;
        if !default_filter(&root) || !pf(&["-ss"], None)?.trim().is_empty() {
            return Err(conflict(
                "Kill switch requires the default macOS filter and an empty PF state table",
            ));
        }
        Ok(())
    }

    pub fn verify(expected: &str) -> Result<(), ErrorBody> {
        preflight()?;
        if anchors()?.first().map(String::as_str) != Some("000.Teleport")
            || !pf(&["-si"], None)?.contains("Status: Enabled")
            || !owned_rules(expected)
            || pf(&["-a", ANCHOR, "-sr"], None)?.trim() != expected.trim()
        {
            return Err(failure());
        }
        Ok(())
    }

    // pfctl expands lists and adds address families. Compare its canonical
    // output with the full installed ruleset, including the order of exceptions.
    fn load(policy: &str) -> Result<String, ErrorBody> {
        pf(&["-a", ANCHOR, "-o", "none", "-v", "-f", "-"], Some(policy))
    }

    pub fn protect(
        owner: &str,
        interface: &str,
        peers: &[TunnelPeer],
    ) -> Result<String, ErrorBody> {
        let policy = rules(Some((interface, peers)))?;
        if owner.len() != 36 || !owner.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(failure());
        }
        preflight()?;
        let installed = occupied()?;
        if token_for(Some(owner))?.is_none() {
            if installed {
                return Err(failure());
            }
            let output = pf(&["-E"], None)?;
            let token = output
                .lines()
                .find_map(|line| line.strip_prefix("Token : ")?.trim().parse::<u64>().ok())
                .ok_or_else(failure)?;
            let tmp = format!("{RECORD}.tmp");
            let save = || -> std::io::Result<()> {
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .truncate(true)
                    .write(true)
                    .mode(0o600)
                    .open(&tmp)?;
                serde_json::to_writer(&mut file, &(owner, token))?;
                fs::rename(&tmp, RECORD)
            };
            if save().is_err() {
                pf(&["-X", &token.to_string()], None)?;
                return Err(failure());
            }
        }
        let expected = load(&policy)?;
        verify(&expected)?;
        Ok(expected)
    }

    // Drop the old utun and endpoint exceptions before a device name can be reused.
    pub fn block_if_owned() -> Result<(), ErrorBody> {
        if record()?.is_some() {
            occupied()?;
            load(&rules(None)?)?;
        }
        Ok(())
    }

    pub fn check(owner: &str) -> Result<bool, ErrorBody> {
        if token_for(Some(owner))?.is_none() {
            return Ok(false);
        }
        let expected = pf(
            &["-a", ANCHOR, "-o", "none", "-nv", "-f", "-"],
            Some(&rules(None)?),
        )?;
        verify(&expected)?;
        Ok(true)
    }

    pub fn release(owner: &str) -> Result<(), ErrorBody> {
        let Some(token) = token_for(Some(owner))? else {
            return Ok(());
        };
        if occupied()? {
            pf(&["-a", ANCHOR, "-F", "rules"], None)?;
        }
        if occupied()? {
            return Err(failure());
        }
        let token = token.to_string();
        if pf(&["-s", "References"], None)?
            .split_whitespace()
            .any(|part| part == token)
        {
            pf(&["-X", &token], None)?;
        }
        fs::remove_file(RECORD).map_err(|_| failure())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn allow_default_scrub_anchor_but_reject_unrelated_filter_rules() {
        let root = r#"anchor "com.apple/*" all"#;
        assert!(default_filter(root));
        assert!(default_filter(&format!(
            "scrub-anchor \"com.apple/*\" all fragment reassemble\n{root}"
        )));
        assert!(!default_filter(&format!("pass quick all\n{root}")));
        assert!(!default_filter(&format!("{root}\nblock all")));
    }

    #[test]
    fn foreign_rules_prevent_replacing_or_flushing_the_anchor() {
        let block = rules(None).unwrap();
        assert!(owned_rules(&block));
        assert!(!owned_rules(&format!("pass out quick all\n{block}")));
        assert!(!owned_rules(&format!("{block}pass out all\n")));
        assert!(!owned_rules("unexpected pfctl output"));
        assert!(!owned_rules(""));
    }

    #[test]
    fn only_a_live_tunnel_has_peer_and_interface_exceptions() {
        let peers = [
            TunnelPeer {
                address: "192.0.2.10:443".parse().unwrap(),
                transport: PeerTransport::Tcp,
            },
            TunnelPeer {
                address: "[2001:db8::1]:8443".parse().unwrap(),
                transport: PeerTransport::Udp,
            },
        ];
        let active = rules(Some(("utun3", &peers))).unwrap();
        assert!(active.contains("on utun3 all no state"));
        assert!(active.contains("proto tcp from any to 192.0.2.10 port 443 no state"));
        assert!(active.contains("proto udp from any to 2001:db8::1 port 8443 no state"));
        let blocked = rules(None).unwrap();
        assert!(!blocked.contains("utun") && !blocked.contains("443"));
        for policy in [active, blocked] {
            assert!(policy.ends_with("block drop out quick all label \"teleport-block\"\n"));
            assert!(!policy.contains("port 53 "));
            #[cfg(target_os = "macos")]
            {
                use std::io::Write;
                let mut parser = std::process::Command::new("/sbin/pfctl")
                    .args([
                        "-a",
                        "com.apple/000.Teleport",
                        "-o",
                        "none",
                        "-nv",
                        "-f",
                        "-",
                    ])
                    .stdout(std::process::Stdio::piped())
                    .stdin(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                parser
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(policy.as_bytes())
                    .unwrap();
                let parsed = parser.wait_with_output().unwrap();
                assert!(parsed.status.success());
                assert!(owned_rules(std::str::from_utf8(&parsed.stdout).unwrap()));
            }
        }
        assert!(rules(Some(("utun0\npass all", &peers))).is_err());
        assert!(rules(Some((
            "utun0",
            &[TunnelPeer {
                address: "192.0.2.1:53".parse().unwrap(),
                transport: PeerTransport::Tcp
            }]
        )))
        .is_err());
    }
}
