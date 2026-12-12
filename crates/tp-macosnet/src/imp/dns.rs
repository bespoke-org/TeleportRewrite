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

use std::net::IpAddr;

use tp_contract::error::{ErrorBody, ErrorCode};

use crate::imp::{args, run, run_ok, tools::NETWORKSETUP};
use crate::model::DnsBackup;
use crate::validate::validate_service_name;

/// Tunnel resolver address. The tunnel data path handles queries sent here.
const SENTINEL_DNS: &str = "198.18.0.2";

/// RFC 2544 reserved tunnel range containing the configurable sentinel.
const TUN_NETWORK_PREFIX: &str = "198.18.0.0/15";

/// Network address and mask for 198.18.0.0/15 as u32 values, avoiding repeated CIDR parsing.
const TUN_NETWORK_V4: u32 = 0xC6_12_00_00; // 198.18.0.0
const TUN_NETMASK_V4: u32 = 0xFF_FE_00_00; // 255.254.0.0 (/15)

// ---------------------------------------------------------------------------
// Public entry points used by imp/mod.rs
// ---------------------------------------------------------------------------

/// Back up DNS for the current primary network service.
///
/// Discard leftover tunnel resolvers from earlier sessions. An empty server list restores DHCP.
pub(crate) fn backup(interface: &str) -> Result<DnsBackup, ErrorBody> {
    let service = service_for_interface(interface)?;
    let current = get_dns(&service)?;

    let (poisoned, servers): (Vec<String>, Vec<String>) =
        current.into_iter().partition(|s| is_sentinel(s));
    if !poisoned.is_empty() {
        // Log to stderr because the helper does not depend on tracing.
        eprintln!(
            "tp-macosnet: service {service} still has tunnel resolvers {poisoned:?}; saving original resolvers {servers:?} (empty restores DHCP)"
        );
    }

    Ok(DnsBackup { service, servers })
}

/// Set DNS for the primary network service. An empty list clears DNS and restores DHCP.
///
/// Every entry must parse as an IP address and be outside the tunnel range. Invalid entries return
/// [`ErrorCode::InvalidRequest`].
pub(crate) fn set(service: &str, servers: &[String]) -> Result<(), ErrorBody> {
    let mut ips = Vec::with_capacity(servers.len());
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
        ips.push(ip);
    }

    apply_servers(service, &ips)
}

/// Restore DNS for the backed-up network service.
///
/// Filter the sentinel again because old snapshots may contain 198.18.0.2. Clear DNS for DHCP if filtering
/// removes the entire list.
pub(crate) fn restore(backup: &DnsBackup) -> Result<(), ErrorBody> {
    validate_service_name(&backup.service)?;

    let ips: Vec<IpAddr> = backup
        .servers
        .iter()
        .filter_map(|raw| match raw.parse::<IpAddr>() {
            Ok(ip) if !is_sentinel_ip(ip) => Some(ip),
            _ => None,
        })
        .collect();

    if ips.len() != backup.servers.len() {
        eprintln!(
            "tp-macosnet: backup for service {} contains a tunnel sentinel or invalid addresses {:?}; restoring {ips:?} after filtering (empty restores DHCP)",
            backup.service, backup.servers
        );
    }

    // Restore the service recorded in the backup, even if another service has since become primary.
    apply_servers(&backup.service, &ips)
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

/// Read the service's DNS addresses. Return an empty list when no line contains an IP.
fn get_dns(service: &str) -> Result<Vec<String>, ErrorBody> {
    validate_service_name(service)?;
    let out = run(NETWORKSETUP, &args(&["-getdnsservers", service]))?;
    Ok(parse_dns_list(&out))
}

/// Write parsed addresses to the service. Use Empty for DHCP and flush caches on success.
fn apply_servers(service: &str, ips: &[IpAddr]) -> Result<(), ErrorBody> {
    validate_service_name(service)?;

    let mut argv = vec!["-setdnsservers".to_string(), service.to_string()];
    if ips.is_empty() {
        argv.push("Empty".to_string());
    } else {
        argv.extend(ips.iter().map(|ip| ip.to_string()));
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

/// Parse -getdnsservers output.
///
/// When DNS is unset, networksetup prints "There aren't any DNS Servers set on Wi-Fi." Otherwise each IP is
/// on its own line. Discard other text.
fn parse_dns_list(output: &str) -> Vec<String> {
    if output.contains("aren't any") {
        return Vec::new();
    }
    output
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .filter(|l| l.parse::<IpAddr>().is_ok())
        .map(|l| l.to_string())
        .collect()
}

/// Match [`SENTINEL_DNS`] or another address in the tunnel subnet.
fn is_sentinel_ip(ip: IpAddr) -> bool {
    if SENTINEL_DNS
        .parse::<IpAddr>()
        .map(|s| s == ip)
        .unwrap_or(false)
    {
        return true;
    }
    match ip {
        IpAddr::V4(a) => (u32::from(a) & TUN_NETMASK_V4) == TUN_NETWORK_V4,
        IpAddr::V6(_) => false,
    }
}

/// Check the sentinel using a textual address. Hostnames and invalid IPs cannot match.
fn is_sentinel(server: &str) -> bool {
    match server.parse::<IpAddr>() {
        Ok(ip) => is_sentinel_ip(ip),
        Err(_) => false,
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
    fn parses_dns_list_and_empty_case() {
        assert_eq!(
            parse_dns_list("1.1.1.1\n8.8.8.8\n"),
            vec!["1.1.1.1", "8.8.8.8"]
        );
        assert!(parse_dns_list("There aren't any DNS Servers set on Wi-Fi.").is_empty());
        assert!(parse_dns_list("There aren't any DNS Servers set on USB LAN.").is_empty());
        // Keep only IPs when informational text or blank lines appear.
        assert_eq!(parse_dns_list("1.1.1.1\nsome note\n\n"), vec!["1.1.1.1"]);
    }

    #[test]
    fn parses_v6_dns() {
        assert_eq!(
            parse_dns_list("2606:4700:4700::1111\n1.1.1.1\n"),
            vec!["2606:4700:4700::1111", "1.1.1.1"]
        );
    }

    // -----------------------------------------------------------------------
    // Sentinel detection: a stale tunnel address must never become an original user setting.
    // -----------------------------------------------------------------------

    #[test]
    fn recognizes_the_tunnel_sentinel() {
        assert!(is_sentinel("198.18.0.2"));
        // The configurable sentinel can be any address in the tunnel range.
        assert!(is_sentinel("198.18.0.1"));
        assert!(is_sentinel("198.19.255.254"));
        // Real resolvers are outside the sentinel range.
        assert!(!is_sentinel("1.1.1.1"));
        assert!(!is_sentinel("8.8.8.8"));
        assert!(!is_sentinel("2606:4700:4700::1111"));
        // Hostnames and malformed text cannot match.
        assert!(!is_sentinel("dns.example.com"));
        assert!(!is_sentinel(""));
        // Adjacent addresses outside the range cannot match.
        assert!(!is_sentinel("198.20.0.1"));
    }

    #[test]
    fn sentinel_is_inside_the_tunnel_prefix() {
        // The sentinel constant must stay within the tunnel subnet so the two tests agree.
        let sentinel: IpAddr = SENTINEL_DNS.parse().unwrap();
        assert!(is_sentinel_ip(sentinel));
        assert!(is_sentinel_ip("198.18.0.0".parse().unwrap()));
        assert!(is_sentinel_ip("198.19.255.255".parse().unwrap()));
        assert!(!is_sentinel_ip("198.20.0.0".parse().unwrap()));
    }

    /// Discard leftover sentinels from backups. Keep user resolvers or record an empty list for DHCP.
    #[test]
    fn backup_drops_only_the_sentinel_from_a_mixed_list() {
        let now = parse_dns_list("198.18.0.2\n1.1.1.1\n");
        let (poisoned, servers): (Vec<String>, Vec<String>) =
            now.into_iter().partition(|s| is_sentinel(s));
        assert_eq!(poisoned, vec!["198.18.0.2"]);
        assert_eq!(
            servers,
            vec!["1.1.1.1"],
            "remove only the sentinel and preserve the user's own DNS"
        );

        let only_sentinel = parse_dns_list("198.18.0.2\n");
        let (_p, servers): (Vec<String>, Vec<String>) =
            only_sentinel.into_iter().partition(|s| is_sentinel(s));
        assert!(
            servers.is_empty(),
            "a lone sentinel means the original DNS is unset (DHCP)"
        );
    }

    /// Older snapshots can contain only 198.18.0.2. Restoring them should clear DNS instead of writing an
    /// unreachable resolver.
    #[test]
    fn restore_strips_sentinel_from_a_legacy_snapshot() {
        let legacy = DnsBackup {
            service: "Wi-Fi".to_string(),
            servers: vec!["198.18.0.2".to_string()],
        };
        let ips: Vec<IpAddr> = legacy
            .servers
            .iter()
            .filter_map(|raw| match raw.parse::<IpAddr>() {
                Ok(ip) if !is_sentinel_ip(ip) => Some(ip),
                _ => None,
            })
            .collect();
        assert!(
            ips.is_empty(),
            "an old backup containing only the sentinel should restore DHCP: {ips:?}"
        );

        // Mixed list: preserve user values.
        let mixed = DnsBackup {
            service: "Wi-Fi".to_string(),
            servers: vec!["198.18.0.2".to_string(), "1.1.1.1".to_string()],
        };
        let ips: Vec<IpAddr> = mixed
            .servers
            .iter()
            .filter_map(|raw| match raw.parse::<IpAddr>() {
                Ok(ip) if !is_sentinel_ip(ip) => Some(ip),
                _ => None,
            })
            .collect();
        assert_eq!(ips, vec!["1.1.1.1".parse::<IpAddr>().unwrap()]);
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
