//! Prepare the selected mode, launch one core and publish readiness after the last required step.

use super::{doh, Core, Session};
use crate::network::Uplink;
use crate::protection::Pins;
use crate::{helper::HelperClient, logs, now_ms, routing::Policy};
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tp_contract::error::{bad_request, internal, ErrorBody, ErrorCode};
use tp_contract::model::{KillSwitch, LogLevel, NoticeSeverity, RunMode, TunnelPeer};
use tp_contract::protocol::PortalTarget;
use tp_helperproto::{SessionRef, TunUpArgs};
use tp_state::{Signal, State};
use tp_xray::{DatapathSpec, XrayClient};
use tp_xrayconf::{OutboundSpec, SessionDns};

/// Maximum wait for the statistics service at startup.
/// After the private socket becomes ready, give the gRPC service a short window to respond. If it cannot, leave
/// SOCKS usable and report the counters as unavailable.
const STATS_WARMUP_DEADLINE: Duration = Duration::from_secs(5);

/// Default TUN parameters until settings expose them.
const TUN_ADDRESSES: [&str; 2] = ["198.18.0.1/15", "fd65:6c65:706f:7274::1/128"];
const TUN_GATEWAY: &str = "198.18.0.1";
const TUN_MTU: u16 = 1420;
const TUN_DEFAULT_ROUTES: &[&str] = &["0.0.0.0/1", "128.0.0.0/1", "::/1", "8000::/1"];

#[derive(Default)]
pub(super) struct ProxyRoutes {
    pub(super) bypass: BTreeSet<Ipv4Addr>,
    pub(super) dns: Pins,
    peers: Option<Vec<TunnelPeer>>,
}

// A physical /32 takes precedence over the tunnel, even for an idle group member.
// Check literal addresses before switching, and the full set after resolving names.
pub(super) fn select_dns_upstream(
    has_ipv4_gateway: bool,
    bypass: &BTreeSet<Ipv4Addr>,
) -> Result<IpAddr, ErrorBody> {
    [Ipv4Addr::new(1, 1, 1, 1), Ipv4Addr::new(1, 0, 0, 1)]
        .into_iter()
        .find(|ip| !has_ipv4_gateway || !bypass.contains(ip))
        .map(IpAddr::V4)
        .ok_or_else(|| {
            ErrorBody::new(
                ErrorCode::Conflict,
                "Both tunnel DNS addresses are used by this portal. Choose another portal.",
            )
        })
}

/// Resolve each distinct host once, before system DNS moves into the tunnel. Lookups run
/// together so a group of unreachable servers costs one resolver timeout.
pub(super) async fn proxy_routes(
    spec: &OutboundSpec,
    kill_switch: KillSwitch,
    pins: Option<&Pins>,
) -> Result<(OutboundSpec, ProxyRoutes), ErrorBody> {
    let mut selected = spec.clone();
    let mut routes = ProxyRoutes::default();
    let endpoints = tp_subs::tunnel_endpoints(&spec.outbound)?;
    let mut hosts = BTreeSet::new();
    let mut lookups = tokio::task::JoinSet::new();
    for (host, ..) in &endpoints {
        if !hosts.insert(host) {
            continue;
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            routes.dns.insert(host.clone(), vec![ip]);
            continue;
        }
        if let Some(pins) = pins {
            if let Some(ips) = pins.get(host) {
                routes.dns.insert(host.clone(), ips.clone());
            }
            continue;
        }
        let host = host.clone();
        lookups.spawn(async move {
            let ips = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map(|addresses| addresses.map(|a| a.ip()).collect::<Vec<_>>());
            (host, ips)
        });
    }
    while let Some(result) = lookups.join_next().await {
        let (host, Ok(mut ips)) = result.map_err(|_| internal("Proxy DNS task failed"))? else {
            continue;
        };
        ips.sort_unstable();
        ips.dedup();
        if !ips.is_empty() {
            routes.dns.insert(host, ips);
        }
    }
    if routes.dns.is_empty() {
        if pins.is_some() {
            return Err(tp_contract::error::conflict(
                "No known address for this portal while direct DNS is blocked",
            ));
        }
        return Err(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            "Could not resolve any proxy endpoint",
        ));
    }
    if selected.is_group() {
        // Prune only this attempt. Recovery and reconnect must retry every saved member.
        let profile = &mut selected.outbound;
        let fallback = profile["routing"]["balancers"][0]["fallbackTag"].clone();
        let members = profile["outbounds"].as_array_mut().unwrap();
        if routes.dns.len() < hosts.len() {
            members.retain(|member| {
                tp_subs::member_host(member).is_ok_and(|h| routes.dns.contains_key(&h))
            });
        }
        if fallback.as_str().is_some_and(|tag| !tag.is_empty())
            && !members.iter().any(|m| m["tag"] == fallback)
        {
            profile["routing"]["balancers"][0]["fallbackTag"] = members[0]["tag"].clone();
        }
    }
    // Xray's interface-bound sockets use the scoped IPv6 default for every member.
    for address in routes.dns.values().flatten() {
        if let IpAddr::V4(ip) = address {
            if !ip.is_loopback() && !ip.is_link_local() {
                routes.bypass.insert(*ip);
            }
        }
    }
    if kill_switch != KillSwitch::Off {
        let mut peers = BTreeSet::new();
        for (host, port, transport) in endpoints {
            if let Some(ips) = routes.dns.get(&host) {
                peers.extend(ips.iter().map(|&ip| TunnelPeer {
                    address: SocketAddr::new(ip, port),
                    transport,
                }));
            }
        }
        let peers = Vec::from_iter(peers);
        TunnelPeer::validate(&peers)?;
        routes.peers = Some(peers);
    }
    routes.dns.retain(|host, _| host.parse::<IpAddr>().is_err());
    Ok((selected, routes))
}

fn session_dns(pins: Pins, forwarder: Option<&super::doh::Forwarder>) -> SessionDns {
    SessionDns {
        pins,
        profile: forwarder.map(|dns| dns.config.clone()),
    }
}

struct Tunnel {
    helper: HelperClient,
    session: SessionRef,
}

pub(super) struct ConnectionInputs {
    mode: RunMode,
    settings: tp_contract::model::SettingsView,
    source: PortalTarget,
    selected: OutboundSpec,
    dns_policy: Option<tp_subs::DnsPolicy>,
    routing: Policy,
}

impl Session {
    pub(super) async fn connection_inputs(&self) -> Result<ConnectionInputs, ErrorBody> {
        let State::Connecting {
            mode, ref node_id, ..
        } = self.state
        else {
            return Err(internal("Startup requires a connecting session"));
        };
        let catalog = self.shared.catalog.lock().await;
        let (source, node) = catalog.connection_entry(node_id)?;
        let settings = self.shared.settings.lock().await;
        Ok(ConnectionInputs {
            mode,
            settings: settings.view(),
            source: PortalTarget::for_node(node_id, source),
            selected: crate::Catalog::outbound(node),
            dns_policy: node.dns.clone(),
            routing: Policy::from_saved(&catalog, &settings, mode, Some(self.tun.protection.state)),
        })
    }

    pub(super) async fn connect(
        &mut self,
        inputs: ConnectionInputs,
        expected: Option<&Uplink>,
    ) -> Result<(), ErrorBody> {
        let ConnectionInputs {
            mode,
            settings,
            source,
            mut selected,
            dns_policy,
            routing,
        } = inputs;
        let started = now_ms();
        self.shared
            .log_daemon(LogLevel::Info, format!("Connecting ({mode:?})"))
            .await;
        let socks_addr = parse_loopback_addr(&settings.socks_listen, "SOCKS listen address")?;
        // RoutingService can mutate the entire policy. Never publish it on a TCP listener.
        let api_dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .map_err(|_| internal("Could not create the private Xray API directory"))?;
        let api_socket = api_dir.path().join("api");
        let xray_bin = self.shared.config.resolve_xray_bin()?;
        // An update can remove a group. Never skip a saved exception.
        routing.validate_groups(&self.shared.geo)?;
        selected.tcp_rules = routing.compile();
        let config_path = self.shared.config.active_config_path();
        let rules = Arc::from(selected.tcp_rules.as_slice());
        let (required_addrs, tunnel, dns, routing) = match mode {
            RunMode::Proxy => {
                let (selected, proxy_dns) = if dns_policy.is_some() {
                    let (selected, routes) = proxy_routes(&selected, KillSwitch::Off, None).await?;
                    (selected, routes.dns)
                } else {
                    (selected, Default::default())
                };
                let dns = self
                    .shared
                    .start_profile_dns(dns_policy, None, &[socks_addr.port()])
                    .await?;
                let (json, routing) = tp_xrayconf::generate_live(&tp_xrayconf::ConfigInputs {
                    dns: session_dns(proxy_dns, dns.as_ref()),
                    listen_socks: socks_addr,
                    api_socket: api_socket.to_owned(),
                    selected,
                    log_level: settings.log_level,
                })?;
                self.shared.config.write_xray_config(&json)?;
                tp_xray::validate_config(&xray_bin, &config_path).await?;
                self.advance(Signal::ConfigReady)?;
                (vec![socks_addr], None, dns, routing)
            }
            RunMode::Tun => {
                let (tunnel, fd, dns, routing) = self
                    .prepare_tunnel(
                        selected,
                        &api_socket,
                        settings.log_level,
                        expected,
                        dns_policy,
                    )
                    .await?;
                (vec![], Some((tunnel, fd)), dns, routing)
            }
        };

        // Store the child before any further fallible work. Only Xray keeps the TUN fd.
        let process = tp_xray::start(&DatapathSpec {
            xray_bin: xray_bin.clone(),
            config_path,
            api_socket: Some(&api_socket),
            required_addrs,
            log_level: settings.log_level,
            tun_fd: tunnel.as_ref().map(|(_, fd)| fd.as_fd()),
        })
        .await?;
        let tunnel = tunnel.map(|(tunnel, _fd)| tunnel);
        let logs = tokio::spawn(logs::pump_logs(Arc::clone(&self.shared), process.logs()));
        let core = self.core.insert(Core {
            source,
            api_dir,
            xray_bin,
            routing,
            rules: Some(rules),
            helper: None,
            dns,
            process,
            logs,
            stats: None,
            sample: None,
        });
        let pid = core.process.pid();
        self.advance(Signal::CoreStarted { pid })?;
        let core = self.core_mut()?;
        doh::during_startup(&mut core.dns, core.process.wait_ready()).await?;
        if let Some(dns) = &mut core.dns {
            core.process.during_startup(dns.wait_ready()).await??;
        }
        let ready_at_ms = now_ms();
        let signal = Signal::CoreReady { at_ms: ready_at_ms };
        if let Some(mut tunnel) = tunnel {
            self.advance(signal)?;
            // A lost reply can mean the routes are already installed. Teardown uses a new socket.
            let commit = tokio::time::timeout(
                Duration::from_secs(20),
                tunnel.helper.commit_routes(&tunnel.session),
            );
            let core = self.core_mut()?;
            doh::during_startup(&mut core.dns, core.process.during_startup(commit))
                .await?
                .map_err(|_| {
                    ErrorBody::new(
                        ErrorCode::HelperUnavailable,
                        "Timed out committing TUN routes",
                    )
                })??;
            if self.tun.protection.state.requires_release() {
                self.core_mut()?.helper = Some(tunnel.helper);
            }
            self.advance(Signal::RoutesCommitted)?;
        } else {
            let shared = Arc::clone(&self.shared);
            let core = self.core_mut()?;
            let warmup = warm_up_stats(&shared, &api_socket, core.routing.direct_ip_tag());
            core.stats =
                doh::during_startup(&mut core.dns, core.process.during_startup(warmup)).await?;
            self.advance(signal)?;
        }
        self.shared
            .log_daemon(
                LogLevel::Info,
                format!(
                    "Connected (PID {pid}, ready in {}ms)",
                    ready_at_ms.saturating_sub(started)
                ),
            )
            .await;
        Ok(())
    }

    fn core_mut(&mut self) -> Result<&mut Core, ErrorBody> {
        self.core
            .as_mut()
            .ok_or_else(|| internal("Missing startup process"))
    }

    /// During recovery, DNS and the kernel default route can lag behind DHCP.
    /// Retry only read-only discovery. Once TUN setup begins, failures require rollback.
    async fn prepare_tunnel(
        &mut self,
        selected: OutboundSpec,
        api_socket: &Path,
        log_level: LogLevel,
        expected: Option<&Uplink>,
        policy: Option<tp_subs::DnsPolicy>,
    ) -> Result<
        (
            Tunnel,
            OwnedFd,
            Option<super::doh::Forwarder>,
            tp_xrayconf::LiveRouting,
        ),
        ErrorBody,
    > {
        let mut delays = [2, 5].into_iter();
        let ((selected, proxy), mut helper, physical) = loop {
            let discovery = async {
                let protection = &self.tun.protection;
                let proxy = proxy_routes(&selected, protection.state, protection.pins()).await?;
                let mut helper = HelperClient::connect_for_tun(&self.tun.socket).await?;
                let physical = helper.discover_physical().await?;
                if expected.is_some_and(|path| path.routers() != physical) {
                    return Err(ErrorBody::new(
                        ErrorCode::DatapathUnavailable,
                        "The default route does not match the current network",
                    )
                    .with_detail(serde_json::json!({"reason": "route_unavailable"})));
                }
                Ok((proxy, helper, physical))
            };
            let error = match discovery.await {
                Ok(found) => break found,
                Err(error) => error,
            };
            let transient = matches!(
                error.code,
                ErrorCode::DatapathUnavailable | ErrorCode::NotFound | ErrorCode::Io
            );
            let Some(seconds) = delays.next().filter(|_| expected.is_some() && transient) else {
                return Err(error);
            };
            tokio::time::sleep(Duration::from_secs(seconds)).await;
        };
        let physical_interface = physical.interface.clone();
        self.shared
            .log_daemon(
                LogLevel::Info,
                format!("Physical uplink: {physical_interface}"),
            )
            .await;

        let dns_upstream = select_dns_upstream(physical.ipv4.is_some(), &proxy.bypass)?;
        // macOS omits IPv4 resolvers on IPv6-only services. Keep the upstream IPv4
        // address because even an IPv6-addressed portal can have IPv4-only egress.
        let dns_server_addr = if physical.ipv4.is_some() {
            dns_upstream
        } else {
            IpAddr::from([0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111])
        };
        // A pre-existing subnet route can outrank the tunnel's /1. The helper checks
        // exact host route conflicts and rolls this route back with the others.
        let mut default_routes = TUN_DEFAULT_ROUTES
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        let prefix = if dns_server_addr.is_ipv4() { 32 } else { 128 };
        default_routes.push(format!("{dns_server_addr}/{prefix}"));
        let addresses = Vec::from(TUN_ADDRESSES.map(str::to_owned));
        // A recovery switch can be superseded before commit. Keep its original
        // pins for switching back, but grant exceptions only for the current peers.
        let pins = match (expected, self.tun.protection.pins()) {
            (Some(_), Some(pins)) => pins,
            _ => &proxy.dns,
        };
        let protection = proxy.peers.map(|peers| (peers, pins.clone()));
        let dns = self
            .shared
            .start_profile_dns(policy, Some(&proxy.dns), &[])
            .await?;
        let (config, routing) = tp_xrayconf::generate_tun_live(&tp_xrayconf::TunConfigInputs {
            dns: session_dns(proxy.dns, dns.as_ref()),
            api_socket: api_socket.to_owned(),
            selected,
            log_level,
            addresses: addresses.clone(),
            gateway: TUN_GATEWAY.to_string(),
            mtu: TUN_MTU,
            dns_server_addr,
            dns_upstream,
            physical_interface: physical_interface.clone(),
        })?;
        self.shared.config.write_xray_config(&config)?;
        // Xray's static preflight opens a utun. Only the running core gets the inherited descriptor.
        self.advance(Signal::ConfigReady)?;

        let session = helper
            .tun_up(
                TunUpArgs {
                    physical,
                    addresses,
                    mtu: TUN_MTU,
                    bypass_routes: proxy.bypass.iter().map(|ip| format!("{ip}/32")).collect(),
                    default_routes,
                    dns_servers: vec![dns_server_addr.to_string()],
                },
                self.tun.protection.owner(),
            )
            .await?;
        // The helper releases an unclaimed session if this connection closes.
        self.tun.remember(&session)?;
        let fd = helper.take_tun_fd(&session).await?;
        if let Some((peers, pins)) = protection {
            self.tun
                .protection
                .arm(&mut helper, &session, peers, pins)
                .await
                .map_err(|error| {
                    error.with_detail(serde_json::json!({"reason":"kill_switch_setup"}))
                })?;
            self.publish_protection();
        }
        // Probe cores have no TUN inbound to select the physical uplink for them.
        *self.shared.probe_interface.lock().await = Some(physical_interface);
        Ok((Tunnel { helper, session }, fd, dns, routing))
    }
}

async fn warm_up_stats(
    shared: &crate::Shared,
    api_socket: &Path,
    direct_ip_tag: &str,
) -> Option<XrayClient> {
    let warmup = async {
        loop {
            if let Ok(client) = XrayClient::connect(api_socket).await {
                if client.sample(direct_ip_tag).await.is_ok() {
                    return client;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    if let Ok(client) = tokio::time::timeout(STATS_WARMUP_DEADLINE, warmup).await {
        return Some(client);
    }
    shared
        .emit_notice(
            NoticeSeverity::Warning,
            ErrorCode::DatapathUnavailable,
            "Statistics service timed out during startup. Traffic statistics are unavailable.",
        )
        .await;
    None
}

/// Parse host:port and allow only loopback listeners. This daemon serves local clients.
fn parse_loopback_addr(raw: &str, what: &str) -> Result<SocketAddr, ErrorBody> {
    let addr: SocketAddr = raw
        .trim()
        .parse()
        .map_err(|e| bad_request(format!("Invalid host:port for {what} ({raw}): {e}")))?;
    if !addr.ip().is_loopback() {
        return Err(bad_request(format!(
            "{what} must use a loopback address (got {addr})"
        )));
    }
    Ok(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tp_contract::model::NodeId;

    #[tokio::test]
    async fn group_routes_are_unique_and_pruning_only_affects_this_connection() {
        let member = |tag: &str, host: &str| {
            json!({
                "tag":tag, "protocol":"trojan", "settings":{"servers":[{"address":host,"port":443}]}
            })
        };
        // Embedded NUL fails locally without sending a DNS query.
        let bad = member("pool-4", "bad\0name");
        let mut spec = OutboundSpec {
            node_id: NodeId::new("test"),
            sniffing: None,
            tcp_rules: Vec::new(),
            outbound: json!({
                "outbounds":[member("pool-0","192.0.2.1"), member("pool-1","192.0.2.1"),
                    member("pool-2","192.0.2.2"),member("pool-3","localhost"),
                    member("pool-5","LOCALHOST"),bad],
                "routing":{"balancers":[{"tag":"auto","selector":["pool-"],"fallbackTag":"pool-4"}]}
            }),
        };
        let (live, routes) = proxy_routes(&spec, KillSwitch::Off, None).await.unwrap();
        assert_eq!(
            routes.bypass,
            BTreeSet::from([Ipv4Addr::new(192, 0, 2, 1), Ipv4Addr::new(192, 0, 2, 2)])
        );
        assert_eq!(routes.dns.len(), 1);
        assert!(routes.dns["localhost"].iter().all(IpAddr::is_loopback));
        assert_eq!(live.outbound["outbounds"].as_array().unwrap().len(), 5);
        assert_eq!(live.outbound["outbounds"][4], member("pool-5", "LOCALHOST"));
        assert_eq!(
            live.outbound["routing"]["balancers"][0]["fallbackTag"],
            "pool-0"
        );
        assert_eq!(
            spec.outbound["routing"]["balancers"][0]["fallbackTag"],
            "pool-4"
        );
        assert_eq!(spec.outbound["outbounds"].as_array().unwrap().len(), 6);
        // Retry with only pinned hosts. Each distinct port still needs its own exception.
        spec.outbound["outbounds"][1]["settings"]["servers"][0]["port"] = json!(8443);
        let (live, routes) = proxy_routes(&spec, KillSwitch::Armed, Some(&Pins::new()))
            .await
            .unwrap();
        assert_eq!(live.outbound["outbounds"].as_array().unwrap().len(), 3);
        let peers = routes.peers.unwrap();
        assert_eq!(peers.len(), 3);
        assert!(peers
            .iter()
            .any(|peer| peer.address == "192.0.2.1:8443".parse().unwrap()));
        // The unresolved member is skipped during lookup. If the previous
        // portal pinned it, switch preflight must validate its port too.
        spec.outbound["outbounds"][5]["settings"]["servers"][0]["port"] = json!(53);
        let (_, mut fresh) = proxy_routes(&spec, KillSwitch::Armed, None).await.unwrap();
        fresh
            .dns
            .insert("bad\0name".into(), vec!["127.0.0.1".parse().unwrap()]);
        assert!(
            matches!(proxy_routes(&spec, KillSwitch::Armed, Some(&fresh.dns)).await,
            Err(e) if e.code == ErrorCode::Conflict)
        );
        spec.outbound["outbounds"] = json!([bad]);
        assert!(proxy_routes(&spec, KillSwitch::Off, None).await.is_err());
    }

    #[test]
    fn dns_avoids_only_installed_bypass_routes() {
        let mut bypass = BTreeSet::new();
        let primary = Ipv4Addr::new(1, 1, 1, 1);
        let alternate = Ipv4Addr::new(1, 0, 0, 1);
        assert_eq!(select_dns_upstream(true, &bypass).unwrap(), primary);
        bypass.insert(primary);
        assert_eq!(select_dns_upstream(true, &bypass).unwrap(), alternate);
        bypass.insert(alternate);
        assert_eq!(
            select_dns_upstream(true, &bypass).unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(select_dns_upstream(false, &bypass).unwrap(), primary);
    }

    #[tokio::test]
    async fn tunnel_requires_one_unambiguous_server_per_proxy() {
        let profile = json!({"outbounds":[{"protocol":"vless","settings":{
            "vnext":[{"address":"192.0.2.1","port":443}],
            "address":"192.0.2.2","port":443
        }}]});
        let node = tp_subs::parse(profile.to_string()).unwrap().nodes.remove(0);
        let mut spec = OutboundSpec {
            node_id: node.id,
            outbound: node.outbound,
            sniffing: node.sniffing,
            tcp_rules: Vec::new(),
        };
        assert!(
            matches!(proxy_routes(&spec, KillSwitch::Off, None).await, Err(e) if e.code == ErrorCode::InvalidRequest)
        );
        spec.outbound["settings"]["address"] = json!(null);
        assert!(proxy_routes(&spec, KillSwitch::Off, None).await.is_ok());
        spec.outbound["streamSettings"] = json!({"network":"xhttp","xhttpSettings":{
            "extra":{"downloadSettings":{"address":"down.test"}}
        }});
        assert!(
            matches!(proxy_routes(&spec, KillSwitch::Off, None).await, Err(e) if e.code == ErrorCode::InvalidRequest)
        );
    }
}
