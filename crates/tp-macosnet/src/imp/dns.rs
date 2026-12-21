//! The service override persists across crashes. Back it up before writing and
//! restore it only while the service still has the full list we installed.
//! Old sessions could leave 198.18.0.2 behind. Never restore tunnel addresses
//! from a backup, even when recovering a snapshot from an older build.

use std::net::{IpAddr, Ipv6Addr};

use tp_contract::error::{bad_request, conflict, ErrorBody, ErrorCode};

use crate::imp::{args, run, run_ok, tools::NETWORKSETUP};
use crate::model::DnsBackup;
use crate::validate::{validate_interface_name, validate_service_name};

const TUN_NETWORK_PREFIX: &str = "198.18.0.0/15";

pub(super) fn backup(interface: &str) -> Result<DnsBackup, ErrorBody> {
    let service = service_for_interface(interface)?;
    let servers = usable_servers(read_service(&service)?);
    Ok(DnsBackup { service, servers })
}

/// Only rollback may clear the service to DHCP.
pub(super) fn validate_override(servers: &[String]) -> Result<(), ErrorBody> {
    if servers.is_empty() {
        return Err(bad_request("Missing tunnel DNS address"));
    }
    for raw in servers {
        let ip = raw.parse().map_err(|_| {
            bad_request(format!("DNS server is not a valid IP address: {raw}"))
                .with_detail(serde_json::json!({ "dns_server": raw }))
        })?;
        if is_sentinel_ip(ip) {
            return Err(bad_request(format!(
                "Refusing DNS server {raw} inside tunnel range {TUN_NETWORK_PREFIX}"
            ))
            .with_detail(serde_json::json!({ "dns_server": raw, "reason": "tunnel_sentinel" })));
        }
    }
    Ok(())
}

/// Compare the complete service setting before touching it. Filtering the live
/// list like a backup could hide a second resolver added during the session.
pub(super) fn restore(backup: &DnsBackup, installed: &[String]) -> Result<(), ErrorBody> {
    let current = read_service(&backup.service)?;
    if !owns_override(&current, installed) {
        return Ok(());
    }
    apply_servers(&backup.service, &usable_servers(backup.servers.clone()))
}

fn owns_override(current: &[String], installed: &[String]) -> bool {
    // Pre-override snapshots may lack the installed list. Only the old
    // tunnel sentinel is recognizable without guessing at user settings.
    if installed.is_empty() {
        return current == ["198.18.0.2"];
    }
    // Compare IPs to tolerate IPv6 formatting changes. A scope added to an
    // unscoped address is an edit, so don't strip it here.
    current.len() == installed.len()
        && current.iter().zip(installed).all(|(live, saved)| {
            live.parse::<IpAddr>()
                .is_ok_and(|ip| saved.parse() == Ok(ip))
        })
}

fn usable_servers(mut servers: Vec<String>) -> Vec<String> {
    let count = servers.len();
    servers.retain(|s| resolver_ip(s).is_some_and(|ip| !is_sentinel_ip(ip)));
    if servers.len() != count {
        eprintln!("tp-macosnet: ignored stale or invalid DNS addresses in the backup");
    }
    servers
}

// Keep the original spelling, including the IPv6 scope, for comparison and restore.
fn resolver_ip(raw: &str) -> Option<IpAddr> {
    if let Some((ip, zone)) = raw.split_once('%') {
        validate_interface_name(zone).ok()?;
        return ip.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }
    raw.parse().ok()
}

/// Find the enabled network service for the physical uplink used by Xray.
fn service_for_interface(interface: &str) -> Result<String, ErrorBody> {
    let out = run(NETWORKSETUP, &args(&["-listnetworkserviceorder"]))?;
    parse_service_for_interface(&out, interface).ok_or_else(|| {
        conflict(format!("No enabled network service found for {interface}"))
            .with_detail(serde_json::json!({ "output": out }))
    })
}

fn read_service(service: &str) -> Result<Vec<String>, ErrorBody> {
    validate_service_name(service)?;
    let output = run(NETWORKSETUP, &args(&["-getdnsservers", service]))?;
    parse_dns_list(service, &output)
}

/// Write parsed addresses to the service. Use Empty for DHCP and flush caches on success.
pub(super) fn apply_servers(service: &str, servers: &[String]) -> Result<(), ErrorBody> {
    validate_service_name(service)?;

    let mut argv = vec!["-setdnsservers".to_string(), service.to_string()];
    if servers.is_empty() {
        argv.push("Empty".to_string());
    } else {
        argv.extend_from_slice(servers);
    }
    run_ok(NETWORKSETUP, &argv)?;
    flush_cache();
    Ok(())
}

/// Refresh DNS caches.
///
/// Send SIGHUP to mDNSResponder and run the legacy dscacheutil flush. Both are best effort; DNS was already
/// set successfully.
fn flush_cache() {
    let _ = run_ok("/usr/bin/dscacheutil", &args(&["-flushcache"]));
    let _ = run_ok("/usr/bin/killall", &args(&["-HUP", "mDNSResponder"]));
}

// ---------------------------------------------------------------------------
// Pure parsers for tests without system changes
// ---------------------------------------------------------------------------

/// Read the first service name with a Device entry from -listnetworkserviceorder.
///
/// Numbered service names are paired with hardware records, separated by blank lines:
///
/// ```text
/// An asterisk (*) denotes that a network service is disabled.
/// (1) Wi-Fi
/// (Hardware Port: Wi-Fi, Device: en0)
///
/// (2) Thunderbolt Bridge
/// (Hardware Port: Thunderbolt Bridge, Device: bridge0)
/// ```
///
/// Check hardware records first: "(Hardware Port: ..., Device: en0)" also begins with a parenthesis.
fn parse_service_for_interface(output: &str, interface: &str) -> Option<String> {
    let mut current: Option<String> = None;
    for line in output.lines() {
        let line = line.trim();

        if line.starts_with("(Hardware Port:") {
            let device = line
                .strip_suffix(')')
                .and_then(|line| line.rsplit_once("Device:"));
            let name = current.take();
            if name.is_some() && device.is_some_and(|(_, device)| device.trim() == interface) {
                return name;
            }
            continue;
        }

        // For example, "(1) Wi-Fi".
        if let Some(rest) = line.strip_prefix('(') {
            current = None;
            if let Some((idx, name)) = rest.split_once(')') {
                // Accept only numeric service indices. Ignore hardware and informational lines.
                if !idx.is_empty() && idx.chars().all(|c| c.is_ascii_digit()) {
                    let name = name.trim();
                    if !name.is_empty() {
                        current = Some(name.to_string());
                    }
                }
            }
        }
    }
    None
}

// A failed read must never masquerade as DHCP or a partial match.
fn parse_dns_list(service: &str, output: &str) -> Result<Vec<String>, ErrorBody> {
    let output = output.trim();
    if output == format!("There aren't any DNS Servers set on {service}.") {
        return Ok(Vec::new());
    }
    let servers: Vec<_> = output
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if servers.is_empty() || servers.iter().any(|s| resolver_ip(s).is_none()) {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            "Could not read the current DNS settings",
        ));
    }
    Ok(servers)
}

fn is_sentinel_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => matches!(ip.octets(), [198, 18 | 19, ..]),
        IpAddr::V6(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Service discovery
    // -----------------------------------------------------------------------

    #[test]
    fn selects_the_uplinks_service_regardless_of_order() {
        let sample = "\
An asterisk (*) denotes that a network service is disabled.
(1) Wi-Fi
(Hardware Port: Wi-Fi, Device: en0)

(2) Thunderbolt Bridge
(Hardware Port: Thunderbolt Bridge, Device: bridge0)

(3) USB 10/100/1000 LAN
(Hardware Port: USB 10/100/1000 LAN, Device: en7)
";
        assert_eq!(
            parse_service_for_interface(sample, "en7").as_deref(),
            Some("USB 10/100/1000 LAN")
        );
        assert_eq!(
            parse_service_for_interface(sample, "en0").as_deref(),
            Some("Wi-Fi")
        );
    }

    #[test]
    fn skips_services_without_a_device() {
        // A service without a Device record (such as an unplugged VPN) cannot be selected or attached to
        // the next service's device.
        let sample = "\
(1) Stale VPN
(2) Wi-Fi
(Hardware Port: Wi-Fi, Device: en0)
";
        assert_eq!(
            parse_service_for_interface(sample, "en0").as_deref(),
            Some("Wi-Fi")
        );
    }

    #[test]
    fn hardware_line_is_not_mistaken_for_a_service_name() {
        // A hardware record also begins with '('. Matching numbered lines first would misclassify the
        // hardware record as a name.
        let sample = "\
(1) Wi-Fi
(Hardware Port: Wi-Fi, Device: en0)
";
        let picked = parse_service_for_interface(sample, "en0").unwrap();
        assert!(
            !picked.contains("Hardware"),
            "hardware line was mistaken for a service name: {picked}"
        );
        assert_eq!(picked, "Wi-Fi");
    }

    #[test]
    fn no_device_anywhere_yields_none() {
        assert!(parse_service_for_interface("", "en0").is_none());
        assert!(parse_service_for_interface("(1) Wi-Fi\n", "en0").is_none());
        assert!(
            parse_service_for_interface("(1) Wi-Fi\n(Hardware Port: Wi-Fi)\n", "en0").is_none(),
            "a service without a Device line cannot be primary"
        );
    }

    #[test]
    fn service_name_keeps_spaces_and_slashes() {
        let sample = "\
(1) USB 10/100/1000 LAN
(Hardware Port: USB 10/100/1000 LAN, Device: en7)
";
        assert_eq!(
            parse_service_for_interface(sample, "en7").as_deref(),
            Some("USB 10/100/1000 LAN")
        );
    }

    // -----------------------------------------------------------------------
    // DNS list parsing
    // -----------------------------------------------------------------------

    #[test]
    fn rollback_requires_the_entire_override() {
        let expected = ["1.1.1.1".into()];
        let owns =
            |output: &str| owns_override(&parse_dns_list("Wi-Fi", output).unwrap(), &expected);
        assert!(owns("1.1.1.1\n"));
        for current in [
            "There aren't any DNS Servers set on Wi-Fi.",
            "192.0.2.1",
            "1.1.1.1\n192.0.2.1",
            "1.1.1.1\nfe80::1%en0",
            "198.18.0.2\n1.1.1.1",
        ] {
            assert!(!owns(current));
        }
        assert!(owns_override(
            &["2606:4700:4700:0:0:0:0:1111".into()],
            &["2606:4700:4700::1111".into()]
        ));
        assert!(!owns_override(&["fe80::1%en0".into()], &["fe80::1".into()]));
        assert!(!owns_override(
            &["1.0.0.1".into(), "1.1.1.1".into()],
            &["1.1.1.1".into(), "1.0.0.1".into()]
        ));
        assert!(owns_override(&["198.18.0.2".into()], &[]));
        assert!(!owns_override(&["192.0.2.1".into()], &[]));
    }

    #[test]
    fn unreadable_settings_are_never_treated_as_dhcp_or_a_partial_match() {
        assert!(
            parse_dns_list("USB LAN", "There aren't any DNS Servers set on USB LAN.")
                .unwrap()
                .is_empty()
        );
        for output in [
            "",
            "1.1.1.1\nunexpected",
            "unknown service",
            "There aren't any DNS Servers set on USB LAN.",
            "There aren't any DNS Servers set on Wi-Fi.\n1.1.1.1",
        ] {
            assert!(parse_dns_list("Wi-Fi", output).is_err());
        }
    }

    // -----------------------------------------------------------------------
    // Sentinel detection: a stale tunnel address must never become an original user setting.
    // -----------------------------------------------------------------------

    #[test]
    fn rejects_stale_resolvers_and_malformed_addresses() {
        for raw in [
            "198.18.0.2",
            "198.18.0.1",
            "198.19.255.254",
            "dns.example.com",
            "",
        ] {
            assert!(usable_servers(vec![raw.into()]).is_empty(), "{raw}");
        }
        for raw in [
            "1.1.1.1",
            "8.8.8.8",
            "2606:4700:4700::1111",
            "198.17.255.255",
            "198.20.0.1",
        ] {
            assert_eq!(usable_servers(vec![raw.into()]), [raw]);
        }
    }

    #[test]
    fn sentinel_is_inside_the_tunnel_prefix() {
        assert!(is_sentinel_ip("198.18.0.2".parse().unwrap()));
        assert!(is_sentinel_ip("198.18.0.0".parse().unwrap()));
        assert!(is_sentinel_ip("198.19.255.255".parse().unwrap()));
        assert!(!is_sentinel_ip("198.20.0.0".parse().unwrap()));
    }

    /// Discard leftover sentinels from backups. Keep user resolvers or record an empty list for DHCP.
    #[test]
    fn backup_drops_only_the_sentinel_from_a_mixed_list() {
        let now = usable_servers(parse_dns_list("Wi-Fi", "198.18.0.2\n1.1.1.1\n").unwrap());
        assert_eq!(now, ["1.1.1.1"]);
        assert!(usable_servers(parse_dns_list("Wi-Fi", "198.18.0.2\n").unwrap()).is_empty());
        assert!(usable_servers(vec!["198.18.0.2".into()]).is_empty());
    }

    #[test]
    fn restores_scoped_ipv6_and_filters_legacy_tunnel_addresses() {
        let saved = parse_dns_list("Wi-Fi", "fe80::1%en0\n1.1.1.1\nfe80::2%4\n").unwrap();
        assert_eq!(saved, ["fe80::1%en0", "1.1.1.1", "fe80::2%4"]);
        assert_eq!(usable_servers(saved.clone()), saved);
        let mut mixed = saved.clone();
        mixed.extend(
            [
                "198.18.0.2",
                "fe80::1%",
                "1.1.1.1%en0",
                "fe80::1%en0%en1",
                "fe80::1%bad zone",
                "not-an-address",
            ]
            .map(String::from),
        );
        assert_eq!(usable_servers(mixed), saved);
    }

    #[test]
    fn only_rollback_can_restore_automatic_dns() {
        assert!(validate_override(&[]).is_err());
        assert!(validate_override(&["not-an-ip".into()]).is_err());
        assert!(validate_override(&["198.18.0.2".into()]).is_err());
        assert!(validate_override(&["2606:4700:4700::1111".into()]).is_ok());
    }

    #[test]
    fn service_name_validation_is_wired_in() {
        assert!(validate_service_name("Wi-Fi").is_ok());
        assert!(validate_service_name("Wi-Fi\n").is_err());
        assert!(
            validate_service_name("Wi-Fi; rm -rf /").is_ok(),
            "argv keeps the value out of the shell"
        );
    }
}
