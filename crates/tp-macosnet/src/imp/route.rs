//! Route table operations: discover the default uplink, look up exact prefixes, and add or delete routes.
//!
//! The implementation follows these rules:
//!
//! 1. Cover each default with two /1 routes. Rollback leaves the original defaults intact.
//!
//! 2. Use netstat -rn -f inet or inet6 to find the previous route for an exact network and prefix
//!    length. route -n get -net uses rtalloc1() longest-prefix matching: it can return 128.0.0.0/1
//!    for 192.0.0.0/1 or a covering route for a /32.
//!    The old lookup could save the /0 gateway as the previous /1 route, causing rollback to
//!    install 0.0.0.0/1 through the physical gateway and send half of IPv4 outside the tunnel. See
//!    [`existing_route`].
//!
//! 3. Deleting an absent route succeeds. Otherwise partial cleanup could interrupt rollback and
//!    leave unrelated changes behind.
//!
//! 4. Normalize destinations with [`Cidr::network`]. Interface CIDRs preserve host bits, while
//!    routes need a network address. Use -host with a bare IP for /32 and /128 to avoid route(8)
//!    rejecting the suffix.
//!
//! Run absolute executable paths with argument arrays (see [`tools`]). Validate the interface name with
//! [`validate_interface_name`] before using it.
//!
//! The imp module compiles only on macOS.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use tp_contract::error::{bad_request, conflict, not_found, ErrorBody};

use crate::imp::{args, run, run_ok, tools};
use crate::model::{Cidr, PhysicalUplink, RouteVia};
use crate::validate::validate_interface_name;

// ---------------------------------------------------------------------------
// Default uplink discovery
// ---------------------------------------------------------------------------

/// Xray binds both families to one interface, preferring the IPv4 default.
pub(crate) fn discover_physical() -> Result<PhysicalUplink, ErrorBody> {
    select_uplink(
        default_route(&["-n", "get", "default"])?,
        default_route(&["-n", "get", "-inet6", "default"])?,
    )
}

fn select_uplink(
    v4: Option<PhysicalUplink>,
    v6: Option<PhysicalUplink>,
) -> Result<PhysicalUplink, ErrorBody> {
    let physical = |p: &PhysicalUplink| !p.interface.starts_with("utun") && p.interface != "lo0";
    let v4 = v4.filter(|p| physical(p) && p.ipv4.is_some());
    let v6 = v6.filter(|p| physical(p) && p.ipv6.is_some());
    if let Some(mut path) = v4 {
        path.ipv6 = v6
            .filter(|v| v.interface == path.interface)
            .and_then(|v| v.ipv6);
        return Ok(path);
    }
    v6.ok_or_else(|| unavailable(not_found("No physical default gateway")))
}

fn default_route(argv: &[&str]) -> Result<Option<PhysicalUplink>, ErrorBody> {
    match run(tools::ROUTE, &args(argv)) {
        Ok(out) => parse_physical_uplink(&out).map(Some),
        Err(e) if stderr_of(&e).is_some_and(is_missing_route) => Ok(None),
        Err(e) => Err(unavailable(e)),
    }
}

/// Tag a route failure so the menu can distinguish it from a deleted destination.
/// Both can produce `NotFound`. Preserve the command diagnostics for the CLI.
pub(super) fn unavailable(mut error: ErrorBody) -> ErrorBody {
    let detail = error.detail.get_or_insert_with(|| serde_json::json!({}));
    if let Some(fields) = detail.as_object_mut() {
        fields.insert("reason".into(), "route_unavailable".into());
    }
    error
}

/// Parse route -n get default. Pure function, testable with captured output.
///
/// Read the gateway and interface fields. No interface means no default route. An interface route can
/// legitimately have no gateway.
fn parse_physical_uplink(output: &str) -> Result<PhysicalUplink, ErrorBody> {
    let (interface, gateway) = route_get_fields(output);
    let interface = interface.ok_or_else(|| {
        unavailable(not_found(
            "No default route: route -n get default returned no interface",
        ))
    })?;
    let (ipv4, ipv6) = match gateway {
        Some(IpAddr::V4(ip)) => (Some(ip), None),
        Some(IpAddr::V6(ip)) => (None, Some(ip)),
        None => (None, None),
    };
    Ok(PhysicalUplink {
        interface,
        ipv4,
        ipv6,
    })
}

/// Extract (interface, gateway) from route -n get output.
fn route_get_fields(output: &str) -> (Option<String>, Option<IpAddr>) {
    let mut interface = None;
    let mut gateway = None;
    for line in output.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("gateway:") {
            // An unparseable value such as link#14 yields None.
            gateway = rest.trim().split('%').next().and_then(|ip| ip.parse().ok());
        } else if let Some(rest) = line.strip_prefix("interface:") {
            interface = Some(rest.trim().to_string());
        }
    }
    (interface, gateway)
}

// ---------------------------------------------------------------------------
// Adding and deleting routes
// ---------------------------------------------------------------------------

/// Install a route to the given [`Cidr`]. [`build_args`] constructs argv.
pub(crate) fn add(
    destination: &crate::model::Cidr,
    via: &crate::model::RouteVia,
) -> Result<(), ErrorBody> {
    run_ok(tools::ROUTE, &build_args("add", destination, via)?)
}

/// Delete a route.
///
/// Treat an absent route as successful cleanup, otherwise rollback could stop midway. Match route(8) stderr
/// with [`is_missing_route`] and return all other errors.
pub(crate) fn delete(
    destination: &crate::model::Cidr,
    via: &crate::model::RouteVia,
) -> Result<(), ErrorBody> {
    let argv = build_args("delete", destination, via)?;
    match run_ok(tools::ROUTE, &argv) {
        Ok(()) => Ok(()),
        Err(e) if stderr_of(&e).is_some_and(is_missing_route) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Extract stderr from the error detail set by imp::run.
fn stderr_of(error: &ErrorBody) -> Option<&str> {
    error.detail.as_ref()?.get("stderr")?.as_str()
}

/// A malformed address or permission error must leave cleanup pending.
fn is_missing_route(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    s.contains("not in table") || s.contains("no such process")
}

/// Build route(8) arguments without running the command.
///
/// ```text
/// -n <add|delete> [-inet6] -host <address> -interface <name>
/// -n <add|delete> [-inet6] -net <network/prefix> <gateway>
/// ```
///
/// Use -host with a bare address for /32 or /128. route -n add -host 255.255.255.255/32 returned bad
/// address (68); other /32 spellings accepted by getaddr() are not guaranteed. Use -net network/prefix
/// otherwise. Reject mismatched address families before invoking route(8).
fn build_args(action: &str, destination: &Cidr, via: &RouteVia) -> Result<Vec<String>, ErrorBody> {
    // Normalize the destination here because interface addresses require Cidr to retain host bits.
    let dest = destination.network();
    let mut v: Vec<String> = vec!["-n".into(), action.into()];

    if dest.is_ipv6() {
        v.push("-inet6".into());
    }

    let is_host = destination.prefix == if dest.is_ipv4() { 32 } else { 128 };
    if is_host {
        // -host accepts bare addresses only, without /32 or /128.
        v.push("-host".into());
        v.push(dest.to_string());
    } else if destination.prefix == 0 {
        v.extend(["-net".into(), "default".into()]);
    } else {
        v.push("-net".into());
        v.push(format!("{dest}/{}", destination.prefix));
    }

    match via {
        RouteVia::Interface { name } => {
            // Validate externally supplied interface names before passing values such as "-rf" to argv.
            validate_interface_name(name)?;
            v.push("-interface".into());
            v.push(name.clone());
        }
        RouteVia::Gateway { addr } | RouteVia::ScopedGateway { addr, .. } => {
            let mut gateway = addr.to_string();
            if let RouteVia::ScopedGateway { interface, .. } = via {
                validate_interface_name(interface)?;
                v.extend(["-ifscope".into(), interface.clone()]);
                if matches!(addr, IpAddr::V6(ip) if ip.is_unicast_link_local()) {
                    gateway = format!("{addr}%{interface}");
                }
            }
            if addr.is_ipv4() != dest.is_ipv4() {
                return Err(bad_request(format!(
                    "Destination {destination} and gateway {addr} have different address families"
                )));
            }
            v.push(gateway);
        }
    }
    Ok(v)
}

// ---------------------------------------------------------------------------
// Exact prefix lookup
// ---------------------------------------------------------------------------

/// A more specific off-link route wins over our /1 even when both adds succeed.
/// Check only at setup. Rollback must always look up the exact routes we own.
pub(super) fn check_ipv6_routes(tunnel: &str) -> Result<(), ErrorBody> {
    let table = run(tools::NETSTAT, &args(&["-rn", "-f", "inet6"]))?;
    if let Some(dest) = ipv6_conflict(&table, tunnel) {
        return Err(
            conflict(format!("IPv6 route {dest} would bypass the tunnel"))
                .with_detail(serde_json::json!({"reason": "route_conflict"})),
        );
    }
    Ok(())
}

fn ipv6_conflict<'a>(table: &'a str, tunnel: &str) -> Option<&'a str> {
    table.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let dest = fields.next()?;
        let gateway = fields.next()?;
        let flags = fields.next()?;
        let interface = fields.next()?;
        // Connected LAN prefixes clone neighbor entries. Static and point-to-point
        // routes can also use link# gateways, so a missing G flag alone is insufficient.
        let connected =
            gateway.starts_with("link#") && flags.contains('C') && !flags.contains(['G', 'S']);
        // A static on-link host route can carry both L and S (UHLS) and outrank the tunnel.
        let neighbor = flags.contains('L') && !flags.contains('S');
        if interface == tunnel || interface == "lo0" || flags.contains('I') || neighbor || connected
        {
            return None;
        }
        let (IpAddr::V6(net), prefix) = parse_netstat_destination(dest)? else {
            return None;
        };
        // Include supernets of global unicast (2000::/3), such as ::/2.
        match prefix {
            2 if net.is_unspecified() => Some(dest),
            3.. if (0x2000..=0x3fff).contains(&net.segments()[0]) => Some(dest),
            _ => None,
        }
    })
}

/// Find any previous route for this exact network address and prefix length.
///
/// # Why route -n get -net <cidr> is unsuitable
///
/// route(8)'s rtmsg() sends DST and mask, but RTM_GET uses rtalloc1() for longest-prefix matching. On a
/// running tunnel with both /1 routes through utun6:
///
/// ```text
/// $ route -n get -net 0.0.0.0/1      → destination: default / mask: 128.0.0.0 / utun6
/// $ route -n get -net 192.0.0.0/1       # Returned the covering 128.0.0.0/1
/// $ route -n get -net 34.135.247.136/32 # Returned 0/1 even with a UGHS host entry
/// $ route -n get -net 0.0.0.0/2      → route: writing to routing socket: not in table
/// ```
///
/// Results for the same /32 varied between samples. Using them as replaced routes can restore the wrong
/// prefix, as seen when 0/1 remained bound to en0.
///
/// # Exact matching
///
/// Parse netstat -rn -f inet or inet6. Match both the normalized destination network and prefix length,
/// using [`parse_netstat_destination`]. Neither IPv4 /1 can match the /0 default or the other /1.
///
/// Propagate a failed lookup so setup and rollback only act on a known route table.
pub(crate) fn existing_route(
    destination: &Cidr,
    via: &RouteVia,
) -> Result<Option<RouteVia>, ErrorBody> {
    let scope = match via {
        RouteVia::ScopedGateway { interface, .. } => Some(interface.as_str()),
        _ => None,
    };
    let family = if destination.addr.is_ipv6() {
        "inet6"
    } else {
        "inet"
    };
    let table = run(tools::NETSTAT, &args(&["-rn", "-f", family]))?;
    Ok(existing_route_in_netstat(&table, destination, scope))
}

/// Find an exact network and prefix in netstat -rn -f <family> output.
///
/// Pure function accepting captured netstat output. When multiple rows have the same prefix, use the first
/// because the text does not identify which one route add replaced.
fn existing_route_in_netstat(
    table: &str,
    destination: &Cidr,
    scope: Option<&str>,
) -> Option<RouteVia> {
    let want_addr = destination.network();
    let want_prefix = destination.prefix;

    for line in table.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.len() < 4 {
            continue; // Headers, blank lines, "Internet:" and statistics
        }
        let (dest, gateway, flags, netif) = (f[0], f[1], f[2], f[3]);

        // The same prefix can appear in the tunnel and on several physical interfaces.
        if flags.contains('L') || flags.contains('I').then_some(netif) != scope {
            continue;
        }

        // In an inet6 table, default means ::/0. The parser otherwise interprets it as 0.0.0.0/0, so use
        // the query family to disambiguate.
        let parsed = if dest == "default" && destination.addr.is_ipv6() {
            Some((IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0))
        } else {
            parse_netstat_destination(dest)
        };
        let Some((net, prefix)) = parsed else {
            continue; // Skip unparseable rows (fail open).
        };
        if net == want_addr && prefix == want_prefix {
            if flags.contains('G') {
                let gateway = gateway.split('%').next().unwrap_or(gateway);
                if let Ok(addr) = gateway.parse::<IpAddr>() {
                    return Some(match scope {
                        Some(interface) => RouteVia::ScopedGateway {
                            addr,
                            interface: interface.into(),
                        },
                        None => RouteVia::Gateway { addr },
                    });
                }
            }
            return Some(RouteVia::Interface {
                name: netif.to_string(),
            });
        }
    }
    None
}

/// Convert a netstat -rn destination into a network address and prefix length.
///
/// Formats follow macOS netstat's netname(), netname6() and domask() in network_cmds/netstat.tproj/route.c:
///
/// default maps to 0.0.0.0/0 unless the caller selects ::/0 for IPv6. IPv4 network routes omit trailing
/// zero octets: 10 = 10.0.0.0/8, 169.254 = 169.254.0.0/16,
///   `192.168.0` = 192.168.0.0/24;
/// Append /P when the mask differs from the natural class mask (/8 for A, /16 for B, /24 otherwise, as in
/// forgemask()): 0/1, 128.0/1, 100.64/10, 172.16/12,
///   `192.168.0/16`, `192.168.0.1/32`;
/// Host routes (RTF_HOST) use routename() and a bare four-octet IP such as 34.135.247.136. A /32 suffix
/// denotes a network route with that mask. IPv6 networks always include /P (fe80::/10, fe80::%en0/64);
/// hosts use bare addresses with optional scope.
///
/// Return None for nonnumeric values, more than four octets, or out-of-range prefixes. The caller skips the
/// row.
fn parse_netstat_destination(key: &str) -> Option<(IpAddr, u8)> {
    if key == "default" {
        return Some((IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));
    }
    // Split off /P first, then remove the optional scope from addresses such as fe80::%en0/64. Cidr
    // comparisons do not include a scope.
    let (addr_raw, prefix_text) = match key.rsplit_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (key, None),
    };
    let addr_text = addr_raw.split('%').next().unwrap_or(addr_raw);
    match prefix_text {
        Some(p) => {
            let prefix: u8 = p.parse().ok()?;
            if let Ok(a) = addr_text.parse::<Ipv4Addr>() {
                return Some((IpAddr::V4(mask_v4(a, prefix)?), prefix));
            }
            if let Ok(a) = addr_text.parse::<Ipv6Addr>() {
                return Some((IpAddr::V6(mask_v6(a, prefix)?), prefix));
            }
            // netstat shortens IPv4 networks such as 0/1 and 128.0/1 by dropping trailing octets.
            let a = parse_v4_shorthand(addr_text)?;
            Some((IpAddr::V4(mask_v4(a, prefix)?), prefix))
        }
        None => {
            if let Ok(a) = addr_text.parse::<Ipv4Addr>() {
                // A bare four-octet IP denotes a host route with implicit /32.
                return Some((IpAddr::V4(a), 32));
            }
            if let Ok(a) = addr_text.parse::<Ipv6Addr>() {
                return Some((IpAddr::V6(a), 128));
            }
            let a = parse_v4_shorthand(addr_text)?;
            let prefix = natural_v4_prefix(a);
            Some((IpAddr::V4(mask_v4(a, prefix)?), prefix))
        }
    }
}

/// IPv4 destinations may omit trailing zero octets: 10, 169.254 or 192.168.0.
fn parse_v4_shorthand(text: &str) -> Option<Ipv4Addr> {
    let mut octets = [0u8; 4];
    let mut n = 0usize;
    for part in text.split('.') {
        if n == 4 {
            return None; // More than four octets
        }
        octets[n] = part.parse().ok()?;
        n += 1;
    }
    (n > 0).then_some(Ipv4Addr::from(octets))
}

/// Without /P, use netstat forgemask()'s classful prefix: /8 for A, /16 for B, /24 for C/D/E.
fn natural_v4_prefix(a: Ipv4Addr) -> u8 {
    match a.octets()[0] {
        0..=127 => 8,
        128..=191 => 16,
        _ => 24,
    }
}

/// Mask the address to obtain its network. Invalid prefixes return None (fail open).
fn mask_v4(a: Ipv4Addr, prefix: u8) -> Option<Ipv4Addr> {
    if prefix > 32 {
        return None;
    }
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    Some(Ipv4Addr::from(u32::from(a) & mask))
}

/// IPv6 equivalent of [`mask_v4`].
fn mask_v6(a: Ipv6Addr, prefix: u8) -> Option<Ipv6Addr> {
    if prefix > 128 {
        return None;
    }
    let mask = if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    };
    Some(Ipv6Addr::from(u128::from(a) & mask))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cidr(text: &str) -> Cidr {
        Cidr::parse(text).expect("valid CIDR fixture")
    }

    // -----------------------------------------------------------------------
    // Default uplink discovery
    // -----------------------------------------------------------------------

    #[test]
    fn parses_default_route_with_gateway() {
        let sample = "\
   route to: default
destination: default
       mask: default
    gateway: 192.168.1.1
  interface: en0
      flags: <UP,GATEWAY,DONE,STATIC,PRCLONING>
";
        let up = parse_physical_uplink(sample).expect("expected physical uplink");
        assert_eq!(up.interface, "en0");
        assert_eq!(up.ipv4, Some("192.168.1.1".parse().unwrap()));
    }

    #[test]
    fn parses_default_route_without_gateway() {
        // An interface route may omit gateway; do not guess an address.
        let sample = "   route to: default\n  interface: utun4\n";
        let up = parse_physical_uplink(sample).expect("expected physical uplink");
        assert_eq!(up.interface, "utun4");
        assert_eq!(up.ipv4, None);
    }

    #[test]
    fn only_usable_gateways_on_the_selected_interface_participate_in_recovery() {
        let v6 = parse_physical_uplink("gateway: fe80::1%en0\ninterface: en0").unwrap();
        for output in [
            "interface: en1",
            "gateway: 192.0.2.1\ninterface: utun4",
            "gateway: 127.0.0.1\ninterface: lo0",
        ] {
            let v4 = parse_physical_uplink(output).unwrap();
            assert_eq!(select_uplink(Some(v4), Some(v6.clone())).unwrap(), v6);
        }
        let mut v4 = parse_physical_uplink("gateway: 192.0.2.1\ninterface: en0").unwrap();
        assert_eq!(
            select_uplink(Some(v4.clone()), Some(v6.clone()))
                .unwrap()
                .ipv6,
            v6.ipv6
        );
        v4.interface = "en1".into();
        assert_eq!(select_uplink(Some(v4.clone()), Some(v6)).unwrap(), v4);
    }

    #[test]
    fn failed_table_dump_cannot_look_like_an_empty_table() {
        use std::os::unix::process::ExitStatusExt;
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: b"Routing tables\n".to_vec(),
            stderr: b"netstat: sysctl: net.route.0.0.dump: Cannot allocate memory".to_vec(),
        };
        assert!(crate::imp::checked_output(tools::NETSTAT, output).is_err());
    }

    #[test]
    fn default_route_without_interface_is_not_a_uplink() {
        let error =
            parse_physical_uplink("   route to: default\n    gateway: 192.168.1.1\n").unwrap_err();
        assert_eq!(error.detail.unwrap()["reason"], "route_unavailable");
    }

    #[test]
    fn route_failure_keeps_the_command_diagnostics() {
        let error = ErrorBody::new(tp_contract::error::ErrorCode::Io, "route failed")
            .with_detail(serde_json::json!({"exit_code": 1}));
        let detail = unavailable(error).detail.unwrap();
        assert_eq!(detail["reason"], "route_unavailable");
        assert_eq!(detail["exit_code"], 1);
    }

    #[test]
    fn unparsable_gateway_line_is_none() {
        let sample = "  gateway: link#14\n  interface: en0\n";
        let up = parse_physical_uplink(sample).unwrap();
        assert_eq!(up.ipv4, None);
    }

    // -----------------------------------------------------------------------
    // Argument construction
    // -----------------------------------------------------------------------

    #[test]
    fn split_default_uses_net_flag_with_cidr() {
        let argv = build_args(
            "add",
            &cidr("0.0.0.0/1"),
            &RouteVia::Interface {
                name: "utun4".into(),
            },
        )
        .unwrap();
        assert_eq!(
            argv,
            vec!["-n", "add", "-net", "0.0.0.0/1", "-interface", "utun4"]
        );
    }

    #[test]
    fn other_half_of_default_keeps_its_network_number() {
        let argv = build_args(
            "add",
            &cidr("128.0.0.0/1"),
            &RouteVia::Interface {
                name: "utun4".into(),
            },
        )
        .unwrap();
        assert_eq!(
            argv,
            vec!["-n", "add", "-net", "128.0.0.0/1", "-interface", "utun4"]
        );
    }

    /// -host requires a bare IP. A /32 suffix can produce "bad address".
    #[test]
    fn host_route_uses_bare_address_not_cidr() {
        let argv = build_args(
            "add",
            &cidr("203.0.113.7/32"),
            &RouteVia::Gateway {
                addr: "192.168.1.1".parse().unwrap(),
            },
        )
        .unwrap();
        assert_eq!(
            argv,
            vec!["-n", "add", "-host", "203.0.113.7", "192.168.1.1"]
        );
        assert!(
            !argv.iter().any(|a| a.contains('/')),
            "-host argument contains a slash: {argv:?}"
        );
    }

    #[test]
    fn ipv6_host_route_is_inet6_and_bare() {
        let argv = build_args(
            "add",
            &cidr("2001:db8::1/128"),
            &RouteVia::Interface {
                name: "utun4".into(),
            },
        )
        .unwrap();
        assert_eq!(
            argv,
            vec![
                "-n",
                "add",
                "-inet6",
                "-host",
                "2001:db8::1",
                "-interface",
                "utun4"
            ]
        );
    }

    #[test]
    fn ipv6_network_route_carries_inet6_flag() {
        let argv = build_args(
            "add",
            &cidr("fe80::/10"),
            &RouteVia::Interface {
                name: "utun4".into(),
            },
        )
        .unwrap();
        assert_eq!(
            argv,
            vec![
                "-n",
                "add",
                "-inet6",
                "-net",
                "fe80::/10",
                "-interface",
                "utun4"
            ]
        );
    }

    /// Normalize destinations containing host bits: 10.1.2.3/8 becomes 10.0.0.0/8.
    #[test]
    fn destination_is_normalized_to_the_network_address() {
        let argv = build_args(
            "delete",
            &cidr("10.1.2.3/8"),
            &RouteVia::Interface {
                name: "utun4".into(),
            },
        )
        .unwrap();
        assert_eq!(
            argv,
            vec!["-n", "delete", "-net", "10.0.0.0/8", "-interface", "utun4"]
        );
    }

    #[test]
    fn gateway_route_appends_the_bare_gateway() {
        let argv = build_args(
            "add",
            &cidr("192.168.0.0/16"),
            &RouteVia::Gateway {
                addr: "192.168.0.1".parse().unwrap(),
            },
        )
        .unwrap();
        assert_eq!(
            argv,
            vec!["-n", "add", "-net", "192.168.0.0/16", "192.168.0.1"]
        );
    }

    #[test]
    fn rejects_cross_family_gateway() {
        assert!(build_args(
            "add",
            &cidr("0.0.0.0/1"),
            &RouteVia::Gateway {
                addr: "fe80::1".parse().unwrap()
            }
        )
        .is_err());
        assert!(build_args(
            "add",
            &cidr("::/1"),
            &RouteVia::Gateway {
                addr: "192.168.0.1".parse().unwrap()
            }
        )
        .is_err());
    }

    #[test]
    fn rejects_interface_name_injection() {
        for bad in ["-rf", "utun0; rm", "utun0/../../x", ""] {
            assert!(
                build_args(
                    "add",
                    &cidr("0.0.0.0/1"),
                    &RouteVia::Interface { name: bad.into() }
                )
                .is_err(),
                "invalid interface name {bad:?} must be rejected before constructing argv"
            );
        }
    }

    #[test]
    fn missing_route_messages_are_recognized() {
        assert!(is_missing_route(
            "route: writing to routing socket: not in table"
        ));
        assert!(is_missing_route("delete net 0.0.0.0: not in table"));
        assert!(!is_missing_route("route: bad address: 255.255.255.255/32"));
        assert!(is_missing_route("route: No Such Process"));
        assert!(is_missing_route("NOT IN TABLE"));
        assert!(!is_missing_route("route: permission denied"));
        assert!(!is_missing_route(""));
    }

    #[test]
    fn stderr_is_read_from_the_error_detail() {
        let e = ErrorBody::new(tp_contract::error::ErrorCode::Io, "route command failed")
            .with_detail(serde_json::json!({ "program": tools::ROUTE, "stderr": "not in table" }));
        assert_eq!(stderr_of(&e), Some("not in table"));
        let e = ErrorBody::new(tp_contract::error::ErrorCode::Io, "no detail");
        assert_eq!(stderr_of(&e), None);
    }

    // -----------------------------------------------------------------------
    // Destination parsing from real netstat output and its netname()/domask() implementation
    // -----------------------------------------------------------------------

    #[test]
    fn netstat_destination_keys_parse_to_their_real_prefixes() {
        let v4 = |ip: &str, p: u8| (IpAddr::V4(ip.parse().unwrap()), p);
        let v6 = |ip: &str, p: u8| (IpAddr::V6(ip.parse().unwrap()), p);
        for (key, want) in [
            ("default", v4("0.0.0.0", 0)),
            ("0/1", v4("0.0.0.0", 1)),
            ("128.0/1", v4("128.0.0.0", 1)),
            ("128/1", v4("128.0.0.0", 1)),
            ("128.0.0.0/1", v4("128.0.0.0", 1)),
            ("10", v4("10.0.0.0", 8)),
            ("169.254", v4("169.254.0.0", 16)),
            ("192.168.0", v4("192.168.0.0", 24)),
            ("100.64/10", v4("100.64.0.0", 10)),
            ("172.16/12", v4("172.16.0.0", 12)),
            ("192.168.0/16", v4("192.168.0.0", 16)),
            ("224.0.0/4", v4("224.0.0.0", 4)),
            ("192.168.0.1/32", v4("192.168.0.1", 32)),
            // Four bare octets denote an RTF_HOST entry with implicit /32.
            ("34.135.247.136", v4("34.135.247.136", 32)),
            ("fe80::/10", v6("fe80::", 10)),
            ("fe80::%en0/64", v6("fe80::", 64)),
            ("::1", v6("::1", 128)),
        ] {
            assert_eq!(parse_netstat_destination(key), Some(want), "key {key}");
        }
        // Unparseable keys return None (assume no previous route).
        assert_eq!(parse_netstat_destination("0.0.0.0/33"), None);
        assert_eq!(parse_netstat_destination("fe80::/129"), None);
        assert_eq!(parse_netstat_destination("1.2.3.4.5"), None);
        assert_eq!(parse_netstat_destination("not-a-key"), None);
        assert_eq!(parse_netstat_destination(""), None);
    }

    // -----------------------------------------------------------------------
    // Exact prefix matching (task-85 regression)
    // -----------------------------------------------------------------------

    #[test]
    fn more_specific_public_ipv6_routes_block_setup_without_affecting_rollback() {
        let local = "default fe80::1%en0 UGcg en0
::/1 utun4 USc utun4
2001:db8:1::/64 link#6 UC en0
2001:db8:1::2 00:11:22:33:44:55 UHLWI en0
2001:db8:1::3 link#6 UHLW en0
2001:db8::4 link#6 UHLSI en0
2001:db8::1 ::1 UHL lo0
2000::/3 fe80::1%en0 UGSI en0
fd00::/8 fe80::1%en0 UGS en0
fe80::%utun5/64 link#5 UCI utun5
ff00::/8 link#5 UmCI utun5";
        assert_eq!(ipv6_conflict(local, "utun4"), None);
        for row in [
            "2000::/3 fe80::1%en0 UGS en0",
            "::/2 fe80::1%en0 UGS en0",
            "2001:db8::42 fe80::1%en0 UGHS en0",
            "2001:db8::42 link#6 UHLS en0",
            "2001:db8::/32 link#5 USc utun5",
            "2000::/3 link#8 USc ppp0",
            "2000::/3 link#8 U ipsec0",
            "2001:db8::/32 link#6 USC en0",
        ] {
            assert_eq!(ipv6_conflict(row, "utun4"), row.split_whitespace().next());
            assert_eq!(existing_route_in_netstat(row, &cidr("::/1"), None), None);
        }
    }

    #[test]
    fn ipv6_gateway_keeps_its_zone_for_setup_and_rollback() {
        let path = parse_physical_uplink("gateway: fe80::1%en0\ninterface: en0").unwrap();
        let via = RouteVia::ScopedGateway {
            addr: path.ipv6.unwrap().into(),
            interface: path.interface,
        };
        let dest = cidr("::/0");
        let table = "default fe80::1%en0 UGcg en0\ndefault fe80::1%en0 UGScI en0";
        assert_eq!(
            existing_route_in_netstat(table, &dest, Some("en0")),
            Some(via.clone())
        );
        for action in ["add", "delete"] {
            assert_eq!(
                build_args(action, &dest, &via).unwrap().join(" "),
                format!("-n {action} -inet6 -net default -ifscope en0 fe80::1%en0")
            );
        }
    }

    #[test]
    fn scoped_gateway_is_distinct_from_the_default_and_other_uplinks() {
        let table = "default 192.0.2.2 UGScg en0\ndefault 192.0.2.1 UGScI en1\ndefault 192.0.2.2 UGScI en0\n";
        let dest = cidr("0.0.0.0/0");
        assert_eq!(
            existing_route_in_netstat(table, &dest, None),
            Some(RouteVia::Gateway {
                addr: "192.0.2.2".parse().unwrap()
            })
        );
        let scoped = RouteVia::ScopedGateway {
            addr: "192.0.2.2".parse().unwrap(),
            interface: "en0".into(),
        };
        assert_eq!(
            existing_route_in_netstat(table, &dest, Some("en0")),
            Some(scoped.clone())
        );
        assert_eq!(existing_route_in_netstat(table, &dest, Some("en2")), None);
        for action in ["add", "delete"] {
            assert_eq!(
                build_args(action, &dest, &scoped).unwrap(),
                [
                    "-n",
                    action,
                    "-net",
                    "default",
                    "-ifscope",
                    "en0",
                    "192.0.2.2"
                ]
            );
        }
    }

    /// Restore the identical prefix: 0.0.0.0/1 matches 0/1; 0.0.0.0/0 matches default.
    #[test]
    fn existing_route_matches_only_the_exact_prefix() {
        let table = "\
Routing tables

Internet:
Destination        Gateway            Flags        Netif Expire
0/1                198.18.0.1         UScg                utun6
default            192.168.0.1        UGScg                 en0
128.0/1            utun6              USc                 utun6
192.168.0/16       192.168.0.1        UGSc                  en0
";
        assert_eq!(
            existing_route_in_netstat(table, &cidr("0.0.0.0/1"), None),
            Some(RouteVia::Interface {
                name: "utun6".into()
            }),
            "0.0.0.0/1 must match 0/1 as an interface route",
        );
        assert_eq!(
            existing_route_in_netstat(table, &cidr("128.0.0.0/1"), None),
            Some(RouteVia::Interface {
                name: "utun6".into()
            }),
            "128.0.0.0/1 must match netstat's 128.0/1 spelling",
        );
        assert_eq!(
            existing_route_in_netstat(table, &cidr("0.0.0.0/0"), None),
            Some(RouteVia::Gateway {
                addr: "192.168.0.1".parse().unwrap()
            }),
            "only 0.0.0.0/0 matches default, which cannot be the previous route for 0.0.0.0/1",
        );
        // A different network must not match just because its prefix length is also /1.
        assert_eq!(
            existing_route_in_netstat(table, &cidr("64.0.0.0/2"), None),
            None
        );
    }

    /// For host routes, an IP gateway yields Gateway, and link#/MAC entries yield Interface.
    #[test]
    fn existing_route_finds_host_routes_and_ignores_arp_gateways() {
        let table = "\
Destination        Gateway            Flags        Netif Expire
default            192.168.0.1        UGScg                 en0
192.168.0.1/32     link#14            UCS                   en0
34.135.247.136     10.1.0.1           UGHSI                 en7
34.135.247.136     192.168.0.1        UGHS                  en0
192.168.0.1        f8:ce:21:e5:36:2a  UHLWI                 en0   1194
";
        assert_eq!(
            existing_route_in_netstat(table, &cidr("192.168.0.1/32"), None),
            Some(RouteVia::Interface { name: "en0".into() }),
            "link# denotes an interface route",
        );
        assert_eq!(
            existing_route_in_netstat(table, &cidr("34.135.247.136/32"), None),
            Some(RouteVia::Gateway {
                addr: "192.168.0.1".parse().unwrap()
            }),
            "host routes with an IP gateway must parse as Gateway",
        );
    }

    /// Neighbor and ARP records (L flag) cannot count as existing routes.
    #[test]
    fn arp_neighbour_entries_are_not_existing_routes() {
        let table = "\
Destination        Gateway            Flags        Netif Expire
192.168.0.77       f8:ce:21:e5:36:2a  UHLWI                 en0   1194
";
        assert_eq!(
            existing_route_in_netstat(table, &cidr("192.168.0.77/32"), None),
            None
        );
    }

    /// No matching prefix returns None so rollback deletes without creating a route.
    #[test]
    fn a_prefix_without_a_route_is_none() {
        let table = "\
Destination        Gateway            Flags        Netif Expire
10                 192.168.0.1        UGSc                  en0
127                127.0.0.1          UCS                   lo0
";
        assert_eq!(
            existing_route_in_netstat(table, &cidr("192.168.0.0/16"), None),
            None
        );
        assert_eq!(
            existing_route_in_netstat("", &cidr("0.0.0.0/1"), None),
            None
        );
        assert_eq!(
            existing_route_in_netstat("Routing tables\n\nInternet:\n", &cidr("0.0.0.0/1"), None),
            None
        );
    }

    /// IPv6 default must match ::/0.
    ///
    /// The word default contains no address-family information. The caller passes the table for the query
    /// family (existing_route selects -f inet or -f inet6), so the tests use matching families.
    #[test]
    fn ipv6_default_row_matches_the_v6_zero_prefix() {
        let table = "\
Routing tables

Internet6:
Destination                             Gateway                         Flags         Netif Expire
default                                 fe80::1                         UGc               en0
fe80::%en0/64                           link#4                          UCS               en0
";
        assert_eq!(
            existing_route_in_netstat(table, &cidr("::/0"), None),
            Some(RouteVia::Gateway {
                addr: "fe80::1".parse().unwrap()
            }),
        );
        // The fe80::%en0/64 interface route must not be replaced by ::/0.
        assert_eq!(
            existing_route_in_netstat(table, &cidr("fe80::/10"), None),
            None,
            "a /10 query must miss when only /64 exists",
        );
    }

    /// A utun interface name in the Gateway column denotes an Interface route.
    #[test]
    fn interface_name_in_gateway_column_becomes_interface_via() {
        let table = "\
Destination        Gateway            Flags        Netif Expire
198.18.0.0/15      utun6              USc                 utun6
";
        assert_eq!(
            existing_route_in_netstat(table, &cidr("198.18.0.0/15"), None),
            Some(RouteVia::Interface {
                name: "utun6".into()
            }),
        );
    }
}
