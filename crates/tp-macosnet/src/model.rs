//! Network configuration and rollback types. See docs/macos.md.
//!
//! The helper-facing interface does not expose daemon, Xray or subscription types.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

use tp_contract::error::{bad_request, ErrorBody};

/// A CIDR preserves host bits (for example 198.18.0.1/15) for assigning interface addresses. Use
/// [`Cidr::network`] for the network address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Cidr {
    pub addr: IpAddr,
    pub prefix: u8,
}

impl Cidr {
    pub fn parse(text: &str) -> Result<Self, ErrorBody> {
        let (addr, prefix) = text
            .split_once('/')
            .ok_or_else(|| bad_request(format!("CIDR missing '/' prefix length: {text}")))?;
        let prefix: u8 = prefix
            .parse()
            .map_err(|_| bad_request(format!("CIDR prefix length is not an integer: {prefix}")))?;
        let addr: IpAddr = addr
            .parse()
            .map_err(|_| bad_request(format!("Invalid CIDR IP address: {addr}")))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        if prefix > max {
            return Err(bad_request(format!(
                "CIDR prefix length {prefix} exceeds maximum {max}: {text}"
            )));
        }
        Ok(Self { addr, prefix })
    }

    pub fn is_ipv4(&self) -> bool {
        self.addr.is_ipv4()
    }

    /// Network address (address AND mask). Normalize before passing routes to route(8).
    pub fn network(&self) -> IpAddr {
        match self.addr {
            IpAddr::V4(a) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - self.prefix)
                };
                IpAddr::V4(Ipv4Addr::from(u32::from(a) & mask))
            }
            IpAddr::V6(a) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u128::MAX << (128 - self.prefix)
                };
                IpAddr::V6(Ipv6Addr::from(u128::from(a) & mask))
            }
        }
    }

    /// Dotted decimal mask for this IPv4 prefix length, used by ifconfig netmask.
    pub fn netmask_v4(&self) -> Result<Ipv4Addr, ErrorBody> {
        match self.addr {
            IpAddr::V4(_) => {
                let mask = if self.prefix == 0 {
                    0
                } else {
                    u32::MAX << (32 - self.prefix)
                };
                Ok(Ipv4Addr::from(mask))
            }
            IpAddr::V6(_) => Err(bad_request(format!("Not an IPv4 CIDR: {self}"))),
        }
    }
}

impl std::fmt::Display for Cidr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

/// How a route reaches its destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RouteVia {
    /// Interface route: `route -n add <dest> -interface <name>`.
    Interface { name: String },
    /// Gateway route: `route -n add <dest> <gateway>`.
    Gateway { addr: IpAddr },
    /// A route for sockets explicitly bound to this interface.
    ScopedGateway { addr: IpAddr, interface: String },
}

/// Installed route. The snapshot records installation order for rollback in reverse.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledRoute {
    pub destination: Cidr,
    pub via: RouteVia,
    /// Previous route for this prefix, if any, to restore on rollback.
    #[serde(default)]
    pub replaced: Option<RouteVia>,
}

/// Interface creation request specified in §5.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunRequest {
    /// Interface addresses in 198.18.0.1/15 form.
    pub addresses: Vec<String>,
    pub mtu: u16,
    /// LAN and gateway host routes installed through the physical gateway before the default routes at commit.
    pub bypass_routes: Vec<String>,
    /// IPv4 half-defaults (0.0.0.0/1 and 128.0.0.0/1) installed through utun at commit.
    pub default_routes: Vec<String>,
    pub dns_servers: Vec<String>,
}

/// Interface creation result specified in §5.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunSession {
    pub id: String,
    pub interface: String,
}

/// Session snapshot state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Setup in progress. A crash requires rollback.
    BringingUp,
    /// Connected and stable.
    Up,
    /// Teardown in progress.
    TearingDown,
}

/// Original user DNS settings saved in the snapshot before changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DnsBackup {
    /// Network service name used by networksetup, for example Wi-Fi.
    pub service: String,
    /// Original DNS servers, excluding the tunnel sentinel (see imp::dns).
    pub servers: Vec<String>,
}

/// Physical uplink interface and gateway used by the helper for bypass routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalUplink {
    pub interface: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<IpAddr>,
}

/// Persistent record of the system changes made for this TUN session.
///
/// Persist completed steps so the next startup can undo routes and DNS changes after power loss or a killed
/// helper.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub session_id: String,
    pub interface: String,
    pub state: SessionState,
    /// Assigned addresses recorded for reference. They disappear with the interface when the fd closes.
    #[serde(default)]
    pub addresses: Vec<Cidr>,
    /// Routes this session owns or is about to install, in installation order.
    #[serde(default)]
    pub installed_routes: Vec<InstalledRoute>,
    /// Bypass and default routes awaiting commit.
    #[serde(default)]
    pub pending_routes: Vec<InstalledRoute>,
    /// DNS servers from TunRequest, applied during commit_routes.
    #[serde(default)]
    pub dns_servers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical: Option<PhysicalUplink>,
    /// Written during commit_routes. None means DNS has not changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dns: Option<DnsBackup>,
}

impl Snapshot {
    /// Incomplete startup or teardown after interruption.
    pub fn is_stale(&self) -> bool {
        self.state != SessionState::Up || !self.pending_routes.is_empty()
    }
}
