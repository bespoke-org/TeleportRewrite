//! Prepare the selected mode, launch one core and publish readiness after the last required step.

use super::{Core, Progress, Session};
use crate::network::Uplink;
use crate::{catalog::PortalSource, helper::HelperClient, logs, now_ms};
use std::net::{IpAddr, SocketAddr};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;
use tp_contract::error::{bad_request, internal, ErrorBody, ErrorCode};
use tp_contract::model::{LogLevel, NoticeSeverity, RunMode};
use tp_datapath::DatapathSpec;
use tp_helperproto::{SessionRef, TunUpArgs};
use tp_state::{Signal, State};
use tp_stats::StatsClient;
use tp_xrayconf::OutboundSpec;

/// Maximum wait for the statistics service at startup.
/// After TCP becomes ready, give the gRPC service a short window to respond. If it cannot, leave
/// SOCKS usable and report the counters as unavailable.
const STATS_WARMUP_DEADLINE: Duration = Duration::from_secs(5);

/// Default TUN parameters until settings expose them.
const TUN_ADDRESS: &str = "198.18.0.1/15";
const TUN_GATEWAY: &str = "198.18.0.1";
const TUN_MTU: u16 = 1420;
// DNS packets follow the TUN route to the selected node. The destination must be a real resolver.
// TODO: Support split DNS by routing tunnel DNS queries to Xray so it can select a resolver per domain.
const TUN_DNS_SERVER: &str = "1.1.1.1";
// TODO: Decide whether to tunnel or block IPv6. These routes leave IPv6 on the uplink.
const TUN_DEFAULT_ROUTES: &[&str] = &["0.0.0.0/1", "128.0.0.0/1"];

struct ProxyRoutes {
    bypass: Vec<String>,
    dns: Option<(String, Vec<IpAddr>)>,
}

/// Resolve once on the physical uplink. After route commit, even resolving the server name
/// through system DNS would require a working connection to that same server.
async fn proxy_routes(endpoint: &str) -> Result<ProxyRoutes, ErrorBody> {
    let addresses = tokio::net::lookup_host(endpoint).await.map_err(|error| {
        ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            format!("Could not resolve the proxy endpoint: {error}"),
        )
    })?;
    let mut ips: Vec<_> = addresses.map(|a| a.ip()).collect();
    ips.sort_unstable();
    ips.dedup();
    if ips.is_empty() {
        return Err(ErrorBody::new(
            ErrorCode::DatapathUnavailable,
            "The proxy hostname resolved to no addresses",
        ));
    }

    // IPv6 traffic is already outside the two IPv4 half-default routes.
    let mut bypass = Vec::new();
    for address in &ips {
        if let IpAddr::V4(ip) = address {
            if !ip.is_loopback() && !ip.is_link_local() {
                bypass.push(format!("{ip}/32"));
            }
        }
    }
    let dns = if endpoint.parse::<SocketAddr>().is_ok() {
        None
    } else {
        let (host, _) = endpoint
            .rsplit_once(':')
            .ok_or_else(|| bad_request("Missing proxy port"))?;
        Some((host.to_owned(), ips))
    };
    Ok(ProxyRoutes { bypass, dns })
}

struct Tunnel {
    helper: HelperClient,
    session: SessionRef,
}

impl Session {
    /// Recovery supplies the expected uplink so discovery can reject a stale
    /// interface or gateway before starting the replacement tunnel.
    pub(super) async fn connect(
        &mut self,
        expected: Option<&Uplink>,
        progress: Progress,
    ) -> Result<(), ErrorBody> {
        let State::Connecting {
            mode, ref node_id, ..
        } = self.state
        else {
            return Err(internal("Startup requires a connecting session"));
        };
        let started = now_ms();
        let node_id = node_id.clone();
        self.shared
            .log_daemon(
                LogLevel::Info,
                format!("Connecting to node {node_id} ({mode:?})"),
            )
            .await;
        let settings = self.shared.settings_view().await;
        let socks_addr = parse_loopback_addr(&settings.socks_listen, "SOCKS listen address")?;
        let api_addr = api_addr_for(socks_addr)?;
        let xray_bin = self.shared.config.resolve_xray_bin()?;
        let (selected, endpoint, source) = {
            let catalog = self.shared.catalog.lock().await;
            let (source, node) = catalog.entries_for(&node_id).next().ok_or_else(|| {
                ErrorBody::new(
                    ErrorCode::NotFound,
                    "The selected destination is no longer in the catalog",
                )
            })?;
            (
                OutboundSpec {
                    node_id: node.id.clone(),
                    outbound: node.outbound.clone(),
                },
                node.endpoint.clone(),
                PortalSource::for_node(&node_id, source),
            )
        };

        let config_path = self.shared.config.active_config_path();
        let (listener, required_addrs, tunnel) = match mode {
            RunMode::Proxy => {
                let json = tp_xrayconf::generate(&tp_xrayconf::ConfigInputs {
                    listen_socks: socks_addr,
                    api_listen: api_addr,
                    selected,
                    log_level: settings.log_level,
                })?;
                self.shared.config.write_xray_config(&json)?;
                tp_datapath::validate_config(&xray_bin, &config_path).await?;
                self.advance(Signal::ConfigReady, progress)?;
                (socks_addr, vec![api_addr], None)
            }
            RunMode::Tun => {
                let tunnel = self
                    .prepare_tunnel(
                        selected,
                        &endpoint,
                        api_addr,
                        settings.log_level,
                        expected,
                        progress,
                    )
                    .await?;
                (api_addr, vec![], Some(tunnel))
            }
        };

        // Store the child before any further fallible work. Only Xray keeps the TUN fd.
        let process = tp_datapath::start(&DatapathSpec {
            xray_bin,
            config_path,
            socks_addr: listener,
            required_addrs,
            log_level: settings.log_level,
            tun_fd: tunnel.as_ref().map(|(_, fd)| fd.as_fd()),
        })
        .await?;
        let tunnel = tunnel.map(|(tunnel, _fd)| tunnel);
        let logs = tokio::spawn(logs::pump_logs(Arc::clone(&self.shared), process.logs()));
        let core = self.core.insert(Core {
            source,
            process,
            logs,
            stats: None,
            sample: None,
        });
        let pid = core
            .process
            .pid()
            .ok_or_else(|| internal("Core PID is unavailable"))?;
        self.advance(Signal::CoreStarted { pid }, progress)?;
        let ready = self.core_mut()?.process.wait_ready().await?;
        let signal = Signal::CoreReady {
            at_ms: ready.ready_at_ms,
        };
        if let Some(mut tunnel) = tunnel {
            self.advance(signal, progress)?;
            // A lost reply can mean the routes are already installed. Teardown uses a new socket.
            let commit = tokio::time::timeout(
                Duration::from_secs(20),
                tunnel.helper.commit_routes(&tunnel.session),
            );
            self.core_mut()?
                .process
                .during_startup(commit)
                .await?
                .map_err(|_| {
                    ErrorBody::new(
                        ErrorCode::HelperUnavailable,
                        "Timed out committing TUN routes",
                    )
                })??;
            self.advance(Signal::RoutesCommitted, progress)?;
        } else {
            self.warm_up_stats(api_addr).await?;
            self.advance(signal, progress)?;
        }
        self.shared
            .log_daemon(
                LogLevel::Info,
                format!(
                    "Connected to {node_id} (PID {pid}, ready in {}ms)",
                    ready.ready_at_ms.saturating_sub(started)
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
        endpoint: &str,
        api_addr: SocketAddr,
        log_level: LogLevel,
        expected: Option<&Uplink>,
        progress: Progress,
    ) -> Result<(Tunnel, OwnedFd), ErrorBody> {
        let mut delays = [2, 5].into_iter();
        let (proxy, mut helper, physical_interface, gateway) = loop {
            let discovery = async {
                let proxy = proxy_routes(endpoint).await?;
                let mut helper = HelperClient::connect_for_tun(&self.tun.socket).await?;
                let (interface, gateway) = helper.discover_physical().await?;
                if expected.is_some_and(|path| {
                    path.interface != interface || gateway != Some(IpAddr::V4(path.router))
                }) {
                    return Err(ErrorBody::new(
                        ErrorCode::DatapathUnavailable,
                        "The default route does not match the current network",
                    )
                    .with_detail(serde_json::json!({"reason": "route_unavailable"})));
                }
                Ok((proxy, helper, interface, gateway))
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
        let uplink = match gateway {
            Some(gateway) => format!("Physical uplink: {physical_interface} (gateway {gateway})"),
            None => format!(
                "Physical uplink: {physical_interface} (no gateway entry, using interface route)"
            ),
        };
        self.shared.log_daemon(LogLevel::Info, uplink).await;

        let config = tp_xrayconf::generate_tun(&tp_xrayconf::TunConfigInputs {
            api_listen: api_addr,
            selected,
            proxy_dns: proxy.dns,
            log_level,
            addresses: vec![TUN_ADDRESS.to_string()],
            gateway: TUN_GATEWAY.to_string(),
            mtu: TUN_MTU,
            dns_server_addr: TUN_DNS_SERVER.to_string(),
            physical_interface: physical_interface.clone(),
        })?;
        self.shared.config.write_xray_config(&config)?;
        // Xray's static preflight opens a utun. Only the running core gets the inherited descriptor.
        self.advance(Signal::ConfigReady, progress)?;

        let session = helper
            .tun_up(TunUpArgs {
                addresses: vec![TUN_ADDRESS.to_string()],
                mtu: TUN_MTU,
                bypass_routes: proxy.bypass,
                default_routes: TUN_DEFAULT_ROUTES.iter().map(|s| s.to_string()).collect(),
                dns_servers: vec![TUN_DNS_SERVER.to_string()],
            })
            .await?;
        // The helper releases an unclaimed session if this connection closes.
        self.tun.remember(&session)?;
        let fd = helper.take_tun_fd(&session).await?;
        // Probe cores have no TUN inbound to select the physical uplink for them.
        *self.shared.probe_interface.lock().await = Some(physical_interface);
        Ok((Tunnel { helper, session }, fd))
    }

    async fn warm_up_stats(&mut self, api_addr: SocketAddr) -> Result<(), ErrorBody> {
        let warmup = async {
            loop {
                if let Ok(client) = StatsClient::connect(api_addr).await {
                    if client.sample().await.is_ok() {
                        return client;
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let warmup = tokio::time::timeout(STATS_WARMUP_DEADLINE, warmup);
        let core = self.core_mut()?;
        match core.process.during_startup(warmup).await? {
            Ok(client) => core.stats = Some(client),
            Err(_) => self.shared.emit_notice(
                NoticeSeverity::Warning,
                ErrorCode::DatapathUnavailable,
                "Statistics service timed out during startup. Traffic statistics are unavailable."
            ).await,
        }
        Ok(())
    }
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

/// Derive the API listener port as SOCKS port + 1 to avoid two ports that can be configured
/// inconsistently.
fn api_addr_for(socks: SocketAddr) -> Result<SocketAddr, ErrorBody> {
    let port = socks
        .port()
        .checked_add(1)
        .ok_or_else(|| bad_request("SOCKS port + 1 overflows. Choose a lower port."))?;
    Ok(SocketAddr::new(socks.ip(), port))
}
