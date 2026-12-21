//! Back up, set and restore system DNS.
//!
//! macOS configures DNS per network service. For example, en0 may belong to Wi-Fi and en1 to USB
//! 10/100/1000 LAN. Read `networksetup -listnetworkserviceorder` to match the physical uplink to its service.
//!
//! The orchestration layer in [`crate::imp`] uses three entry points:
//!
//! | Function | When | Purpose |
//! | --- | --- | --- |
//! | [`backup`] | Before commit_routes changes DNS | Save original settings |
//! | [`set`] | During commit_routes | Apply DNS or clear the list for DHCP |
//! | [`restore`] | During tun_down or restore_stale | Restore saved settings |
//!
//! # Persistent DNS settings
//!
//! Values set by networksetup persist after tunnel teardown. Leaving the tunnel resolver in place can make
//! all sites unreachable. Save the original settings before changing them and restore them on rollback. The
//! caller persists them in [`crate::model::Snapshot`] so they survive helper termination.
//!
//! # Tunnel resolver sentinel
//!
//! The tunnel DNS sentinel, 198.18.0.2, belongs to the RFC 2544 reserved range 198.18.0.0/15. A previous
//! session may have left it in the system DNS list. Saving that as the original value would restore an
//! unreachable resolver after every session.
//!
//! [`backup`] removes sentinel addresses. An empty result means DNS was unset and should revert to DHCP.
//! [`restore`] repeats the filter for older snapshots. [`set`] rejects addresses in the tunnel range
//! because callers should not pass a sentinel as user DNS.
//!
//! # Command execution
//!
//! Use an absolute executable path ([`crate::imp::tools::NETWORKSETUP`]) and an argument array with
//! [`crate::imp::run`]. Validate service names with [`crate::validate::validate_service_name`].

use std::net::{IpAddr, Ipv6Addr};

use tp_contract::error::{ErrorBody, ErrorCode};

use crate::imp::{args, run, run_ok, tools::NETWORKSETUP};
use crate::model::DnsBackup;
use crate::validate::{validate_interface_name, validate_service_name};

const TUN_NETWORK_PREFIX: &str = "198.18.0.0/15";

// ---------------------------------------------------------------------------
// Public entry points used by imp/mod.rs
// ---------------------------------------------------------------------------

/// Back up DNS for the current primary network service.
///
/// Discard leftover tunnel resolvers from earlier sessions. An empty server list restores DHCP.
pub(crate) fn backup(interface: &str) -> Result<DnsBackup, ErrorBody> {
    let service = service_for_interface(interface)?;
    let servers = usable_servers(read_service(&service)?);
    Ok(DnsBackup { service, servers })
}

/// Set DNS for the primary network service. An empty list clears DNS and restores DHCP.
///
/// Every entry must parse as an IP address and be outside the tunnel range. Invalid entries return
/// [`ErrorCode::InvalidRequest`].
pub(crate) fn set(service: &str, servers: &[String]) -> Result<(), ErrorBody> {
    for raw in servers {
        let ip: IpAddr = raw.parse().map_err(|_| {
            ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!("DNS server is not a valid IP address: {raw}"),
            )
            .with_detail(serde_json::json!({ "dns_server": raw }))
        })?;
        if is_sentinel_ip(ip) {
            return Err(ErrorBody::new(
                ErrorCode::InvalidRequest,
                format!("Refusing DNS server {raw} inside tunnel range {TUN_NETWORK_PREFIX}"),
            )
            .with_detail(serde_json::json!({
                "dns_server": raw,
                "reason": "tunnel_sentinel",
            })));
        }
    }

    apply_servers(service, servers)
}

/// Compare the complete service setting before touching it. Filtering the live
/// list like a backup could hide a second resolver added during the session.
pub(crate) fn restore(backup: &DnsBackup, installed: &[String]) -> Result<(), ErrorBody> {
    let current = read_service(&backup.service)?;
    if owns_override(&current, installed) {
        apply_servers(&backup.service, &usable_servers(backup.servers.clone()))?;
    }
    Ok(())
}

fn owns_override(current: &[String], installed: &[String]) -> bool {
    // Pre-override snapshots may lack the installed list. Only the old
    // tunnel sentinel is recognizable without guessing at user settings.
    if installed.is_empty() {
        return current == ["198.18.0.2"];
    }
    current.len() == installed.len()
        && current
            .iter()
            .zip(installed)
            .all(|(a, b)| a.parse::<IpAddr>().is_ok_and(|ip| b.parse() == Ok(ip)))
}

fn usable_servers(mut servers: Vec<String>) -> Vec<String> {
    let count = servers.len();
    servers.retain(|s| is_usable_resolver(s));
    if servers.len() != count {
        eprintln!("tp-macosnet: ignored stale or invalid DNS addresses in the backup");
    }
    servers
}

// A link-local IPv6 resolver needs its original interface scope to be usable.
// Keep the spelling networksetup returned, including the zone after '%'.
fn is_usable_resolver(raw: &str) -> bool {
    match raw.split_once('%') {
        Some((ip, zone)) => ip.parse::<Ipv6Addr>().is_ok() && validate_interface_name(zone).is_ok(),
        None => raw.parse::<IpAddr>().is_ok_and(|ip| !is_sentinel_ip(ip)),
    }
}

// ---------------------------------------------------------------------------
// networksetup calls
// ---------------------------------------------------------------------------

/// Find the enabled network service for the physical uplink used by Xray.
fn service_for_interface(interface: &str) -> Result<String, ErrorBody> {
    let out = run(NETWORKSETUP, &args(&["-listnetworkserviceorder"]))?;
    parse_service_for_interface(&out, interface).ok_or_else(|| {
        ErrorBody::new(
            ErrorCode::Conflict,
            format!("No enabled network service found for {interface}"),
        )
        .with_detail(serde_json::json!({ "output": out }))
    })
}

fn read_service(service: &str) -> Result<Vec<String>, ErrorBody> {
    validate_service_name(service)?;
    parse_dns_list(&run(NETWORKSETUP, &args(&["-getdnsservers", service]))?)
}

/// Write parsed addresses to the service. Use Empty for DHCP and flush caches on success.
fn apply_servers(service: &str, servers: &[String]) -> Result<(), ErrorBody> {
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
fn parse_dns_list(output: &str) -> Result<Vec<String>, ErrorBody> {
    let output = output.trim();
    if !output.contains('\n') && output.starts_with("There aren't any DNS Servers set on ") {
        return Ok(Vec::new());
    }
    let servers: Vec<_> = output
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if servers.is_empty()
        || servers
            .iter()
            .any(|s| s.parse::<IpAddr>().is_err() && !is_usable_resolver(s))
    {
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
    fn rollback_requires_the_entire_override_even_after_restart() {
        let expected = ["1.1.1.1".into()];
        let owns = |output: &str| owns_override(&parse_dns_list(output).unwrap(), &expected);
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
        assert!(owns_override(&["198.18.0.2".into()], &[]));
        assert!(!owns_override(&["192.0.2.1".into()], &[]));
    }

    #[test]
    fn unreadable_settings_are_never_treated_as_dhcp_or_a_partial_match() {
        assert!(
            parse_dns_list("There aren't any DNS Servers set on USB LAN.")
                .unwrap()
                .is_empty()
        );
        for output in ["", "1.1.1.1\nunexpected", "unknown service"] {
            assert!(parse_dns_list(output).is_err());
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
            assert!(!is_usable_resolver(raw), "{raw}");
        }
        for raw in [
            "1.1.1.1",
            "8.8.8.8",
            "2606:4700:4700::1111",
            "198.17.255.255",
            "198.20.0.1",
        ] {
            assert!(is_usable_resolver(raw), "{raw}");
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
        let now = usable_servers(parse_dns_list("198.18.0.2\n1.1.1.1\n").unwrap());
        assert_eq!(now, ["1.1.1.1"]);
        assert!(usable_servers(parse_dns_list("198.18.0.2\n").unwrap()).is_empty());
        assert!(usable_servers(vec!["198.18.0.2".into()]).is_empty());
    }

    #[test]
    fn restores_scoped_ipv6_and_filters_legacy_tunnel_addresses() {
        let saved = parse_dns_list("fe80::1%en0\n1.1.1.1\nfe80::2%4\n").unwrap();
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

    /// set must reject invalid IPs and tunnel addresses.
    #[test]
    fn set_rejects_non_ip_and_sentinel_servers() {
        let rejects_non_ip: Result<IpAddr, _> = "not-an-ip".parse::<IpAddr>();
        assert!(rejects_non_ip.is_err());
        assert!(is_sentinel_ip("198.18.0.2".parse().unwrap()));
        // Accept all valid user DNS entries here.
        for ok in ["1.1.1.1", "8.8.8.8", "2606:4700:4700::1111"] {
            let ip: IpAddr = ok.parse().unwrap();
            assert!(!is_sentinel_ip(ip), "{ok} must not match the sentinel");
        }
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
