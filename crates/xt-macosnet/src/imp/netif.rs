//! Translate a [`Cidr`] into an ifconfig(8) address assignment.
//!
//! Assign addresses to an existing interface. [`super::utun`] owns creation and teardown; [`super::route`]
//! and [`super::dns`] handle routes and DNS.
//!
//! # Why utun repeats the IPv4 address
//!
//! utun is point-to-point, so ifconfig inet takes both local and peer addresses. Using the same value for
//! both with the actual netmask is standard practice:
//!
//! Routes using -interface utunN work without maintaining an unused synthetic peer address.
//!
//! For IPv6, pass `inet6 <address> prefixlen <n>` without a peer argument.
//!
//! # Command validation
//!
//! Use the absolute executable path and separate arguments through [`crate::imp::run`]. Validate the
//! interface name with [`validate_interface_name`] before constructing argv so GUI input cannot introduce
//! an option or shell syntax.

use xt_contract::error::ErrorBody;

use crate::imp::tools::IFCONFIG;
use crate::imp::{args, run_ok};
use crate::model::Cidr;
use crate::validate::validate_interface_name;

/// Assign an address to utun and bring it up.
///
/// * IPv4: `ifconfig <if> inet <addr> <addr> netmask <mask> mtu <mtu> up`
/// * IPv6: `ifconfig <if> inet6 <addr> prefixlen <prefix> mtu <mtu> up`
///
/// [`Cidr::netmask_v4`] converts the prefix to a mask: zero for /0, otherwise u32::MAX << (32-prefix). IPv6
/// skips this branch.
///
/// run_ok puts ifconfig's exit code and stderr in ErrorBody.detail so imp::tun_up can roll back the
/// interface.
pub(crate) fn configure_address(interface: &str, address: &Cidr, mtu: u16) -> Result<(), ErrorBody> {
    validate_interface_name(interface)?;
    let argv = ifconfig_args(interface, address, mtu)?;
    run_ok(IFCONFIG, &argv)
}

/// Construct ifconfig arguments for the address family.
///
/// Keep argument generation separate from execution so tests never need to change interfaces.
fn ifconfig_args(interface: &str, address: &Cidr, mtu: u16) -> Result<Vec<String>, ErrorBody> {
    let mtu = mtu.to_string();
    Ok(match address.addr {
        std::net::IpAddr::V4(v4) => {
            let mask = address.netmask_v4()?.to_string();
            let ip = v4.to_string();
            // Point-to-point: use the same local and peer address.
            args(&[
                interface,
                "inet",
                &ip,
                &ip,
                "netmask",
                &mask,
                "mtu",
                &mtu,
                "up",
            ])
        }
        std::net::IpAddr::V6(v6) => {
            let ip = v6.to_string();
            let prefix = address.prefix.to_string();
            args(&[
                interface,
                "inet6",
                &ip,
                "prefixlen",
                &prefix,
                "mtu",
                &mtu,
                "up",
            ])
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cidr(text: &str) -> Cidr {
        Cidr::parse(text).expect("test CIDR must be valid")
    }

    /// IPv4 requires the address twice (local and peer) and its actual netmask.
    #[test]
    fn ipv4_duplicates_address_and_carries_netmask() {
        let argv = ifconfig_args("utun4", &cidr("198.18.0.1/15"), 1420).unwrap();
        assert_eq!(
            argv,
            args(&[
                "utun4",
                "inet",
                "198.18.0.1",
                "198.18.0.1",
                "netmask",
                "255.254.0.0",
                "mtu",
                "1420",
                "up",
            ])
        );
    }

    /// A /0 uses a zero mask; shifting a u32 by 32 would panic.
    #[test]
    fn ipv4_prefix_zero_yields_zero_mask() {
        let argv = ifconfig_args("utun4", &cidr("0.0.0.0/0"), 1500).unwrap();
        assert_eq!(argv[4], "netmask");
        assert_eq!(argv[5], "0.0.0.0");
    }

    /// IPv6 uses prefixlen without a netmask or peer address.
    #[test]
    fn ipv6_uses_prefixlen() {
        let argv = ifconfig_args("utun7", &cidr("fd00::1/64"), 1420).unwrap();
        assert_eq!(
            argv,
            args(&[
                "utun7",
                "inet6",
                "fd00::1",
                "prefixlen",
                "64",
                "mtu",
                "1420",
                "up",
            ])
        );
        assert!(!argv.iter().any(|a| a == "netmask"));
        assert_eq!(argv.iter().filter(|a| *a == "fd00::1").count(), 1);
    }

    /// Reject invalid interface names before invoking ifconfig. This test never touches the interface.
    #[test]
    fn rejects_bad_interface_name_before_running() {
        assert!(configure_address("-rf", &cidr("198.18.0.1/15"), 1420).is_err());
        assert!(configure_address("utun0; rm -rf /", &cidr("198.18.0.1/15"), 1420).is_err());
        assert!(configure_address("", &cidr("198.18.0.1/15"), 1420).is_err());
    }
}
