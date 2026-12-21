//! tp-xrayconf: pure Xray configuration generation from nodes and settings.
//!
//! Identical inputs yield identical output without files, processes or clocks. Unit tests check the
//! generated configuration and the real core validates it separately using xray run -test -c.
//!
//! Only tp-contract is required. Generation consumes an outbound tag and JSON object, independently of how
//! ParsedNode was produced.
//!
//! Each mode has its own entry point:
//!
//! [`generate`] builds SOCKS and API inbounds with selected-node and direct outbounds. [`generate_tun`]
//! builds a native TUN inbound and API inbound. The helper supplies the utun descriptor separately via
//! XRAY_TUN_FD.
//!
//! A node switch regenerates the configuration and restarts the core. Reloading it in place could leave the
//! configuration file out of sync with the running process.
//!
//! # Why autoSystemRoutingTable is empty
//!
//! The privileged helper creates the TUN interface, configures addresses and routes, and passes the fd to
//! the core. Letting Xray install its own routes would leave the helper snapshot incomplete. After a crash,
//! these untracked routes could persist and interrupt network connectivity.
//!
//! The owner of the snapshot owns the routes. Write an explicit empty array so tests and diagnostics can
//! verify the routing decision. autoOutboundsInterface and sockopt.interface on direct prevent route loops
//! (see [`generate_tun`]).

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};

use serde_json::{json, Map, Value};
use tp_contract::error::{bad_request, ErrorBody, ErrorCode};
use tp_contract::model::{LogLevel, NodeId};

/// Prefix for outbound tags. The stable NodeId in `node-<id>` keeps routing rules and StatsService counters
/// aligned across generations.
pub const NODE_TAG_PREFIX: &str = "node-";
/// SOCKS inbound tag used by backend-3 to filter statistics.
pub const SOCKS_TAG: &str = "socks";
/// API inbound tag.
pub const API_TAG: &str = "api";
/// Direct outbound tag.
pub const DIRECT_TAG: &str = "direct";
/// TUN inbound tag used by backend-3 to filter statistics.
pub const TUN_TAG: &str = "tun-in";
const DNS_UPSTREAM: &str = "dns-upstream";

/// Minimum MTU. Smaller values, such as 576, can fragment handshakes and make transfers fail after
/// connection. u16 supplies the upper bound of 65535.
const MTU_MIN: u16 = 1200;

/// A single proxy outbound or a complete group with profile-local member tags.
#[derive(Clone, Debug, PartialEq)]
pub struct OutboundSpec {
    pub node_id: NodeId,
    pub outbound: Value,
    pub sniffing: Option<Value>,
    pub tcp_rules: Vec<tp_contract::model::TcpRule>,
}

impl OutboundSpec {
    pub fn is_group(&self) -> bool {
        self.outbound.get("protocol").is_none() && self.outbound.get("outbounds").is_some()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionDns {
    /// Proxy hostnames resolved before changing routes.
    pub pins: BTreeMap<String, Vec<IpAddr>>,
    pub profile: Option<ProfileDns>,
}

/// Session-local sockets. Only the daemon needs the private DoH paths and query strings.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileDns {
    pub internal_tcp_port: u16,
    pub relay: Option<RelayPorts>,
    pub destinations: Vec<DohDestination>,
}

/// Xray sends both transports over loopback UDP. The destination port
/// tells the forwarder whether to apply the original client's UDP limit.
#[derive(Clone, Debug, PartialEq)]
pub struct RelayPorts {
    pub udp: u16,
    pub tcp: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DohDestination {
    pub socket: std::path::PathBuf,
    pub host: String,
    pub port: u16,
}

/// All inputs for generate. The daemon derives api_listen as the SOCKS port plus one, so users cannot
/// accidentally configure inconsistent ports.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigInputs {
    pub dns: SessionDns,
    pub listen_socks: SocketAddr,
    pub api_listen: SocketAddr,
    pub selected: OutboundSpec,
    pub log_level: LogLevel,
}

/// Inputs to [`generate_tun`], separate from [`ConfigInputs`] for proxy mode.
///
/// The kernel chooses a free utun name. The helper supplies the fd to the core via XRAY_TUN_FD. Neither
/// belongs in a portable configuration file.
#[derive(Clone, Debug, PartialEq)]
pub struct TunConfigInputs {
    pub dns: SessionDns,
    /// Loopback address for the API inbound used by StatsService.
    pub api_listen: SocketAddr,
    pub selected: OutboundSpec,
    pub log_level: LogLevel,
    /// TUN addresses such as ["198.18.0.1/15"], written to Xray's gateway field.
    pub addresses: Vec<String>,
    /// utun gateway: the host portion of `addresses[0]`, for example 198.18.0.1.
    pub gateway: String,
    pub mtu: u16,
    /// System DNS destination intercepted by the tunnel.
    pub dns_server_addr: IpAddr,
    /// Resolver reached through the selected portal.
    pub dns_upstream: IpAddr,
    /// Physical interface name, for example en0. Bind outgoing sockets to it to prevent route loops.
    pub physical_interface: String,
}

/// Generate the main proxy-mode configuration.
pub fn generate(input: &ConfigInputs) -> Result<String, ErrorBody> {
    let socks = input.listen_socks;
    let api = input.api_listen;
    validate_proxy(socks, api)?;
    // Xray also accepts HTTP proxy requests on this loopback SOCKS port.
    let inbound = json!({
        "protocol": "socks", "listen": socks.ip(), "port": socks.port(),
        "settings": { "auth": "noauth", "udp": true, "userLevel": 0 }
    });
    finish_session(
        inbound,
        api,
        &input.selected,
        input.log_level,
        &input.dns,
        None,
    )
}

fn finish_session(
    mut inbound: Value,
    api: SocketAddr,
    selected: &OutboundSpec,
    log_level: LogLevel,
    session_dns: &SessionDns,
    tun: Option<&TunConfigInputs>,
) -> Result<String, ErrorBody> {
    if !api.ip().is_loopback() {
        return Err(
            bad_request(format!("API inbound must listen on loopback, got {api}"))
                .with_detail(json!({ "api_listen": api })),
        );
    }
    let pins = &session_dns.pins;
    let profile = session_dns.profile.as_ref();
    let uses_xray_dns = tun.is_some() || profile.is_some();
    let tag = if tun.is_some() { TUN_TAG } else { SOCKS_TAG };
    inbound["tag"] = json!(tag);
    if let Some(sniffing) = &selected.sniffing {
        inbound["sniffing"] = sniffing.clone();
    }
    let mut root = Map::new();
    root.insert("log".into(), log_section(log_level));
    root.insert("api".into(), api_section());
    root.insert("stats".into(), json!({}));
    root.insert("policy".into(), policy_section());
    root.insert(
        "inbounds".into(),
        json!([inbound, {
            "tag": API_TAG, "listen": api.ip(), "port": api.port(),
            "protocol": "dokodemo-door", "settings": { "address": api.ip() }
        }]),
    );
    let mut outbounds = Vec::new();
    let api_rule = json!({"type":"field", "inboundTag":[API_TAG], "outboundTag":API_TAG});
    let mut rules = vec![api_rule];
    let mut sources = vec![tag];
    let mut dns = json!({});
    if let Some(profile) = profile {
        if profile.internal_tcp_port == 0 || profile.destinations.is_empty() {
            return Err(bad_request("Missing profile DNS sockets"));
        }
        // tcp+local can only reach the daemon. Each HTTPS client uses its own
        // fixed-destination Unix socket so even a hostname needs no local lookup.
        // Xray otherwise caches a transient SERVFAIL for five minutes.
        dns = json!({"servers":[format!("tcp+local://127.0.0.1:{}",profile.internal_tcp_port)],
            "queryStrategy":"UseIP", "disableCache":true});
        let inbounds = root["inbounds"].as_array_mut().unwrap();
        for (i, dest) in profile.destinations.iter().enumerate() {
            let tag = match i {
                0 => "doh-0",
                1 => "doh-1",
                _ => return Err(bad_request("Too many DoH servers")),
            };
            sources.push(tag);
            inbounds.push(
                json!({"tag":tag, "listen":dest.socket, "protocol":"dokodemo-door",
                "settings":{"address":dest.host,"port":dest.port,"network":"tcp"}}),
            );
        }
    } else if let Some(tun) = tun {
        sources.push(DNS_UPSTREAM);
        let upstream = SocketAddr::new(tun.dns_upstream, 53);
        dns = json!({"servers":[format!("tcp://{upstream}")], "tag":DNS_UPSTREAM});
    }
    let route = add_portal(&mut root, &mut outbounds, selected, &sources)?;
    if uses_xray_dns {
        if !pins.is_empty() {
            dns["hosts"] = pinned_hosts(pins)?;
        }
        for proxy in &mut outbounds {
            // Keep the hostname for TLS while bootstrapping from the session's static pins.
            set_socket_option(proxy, "addressPortStrategy", None)?;
            // Even a literal SOCKS server can return a hostname for its UDP relay.
            // Never let an unsuccessful profile lookup fall through to the OS.
            if profile.is_some() || !pins.is_empty() {
                set_socket_option(proxy, "domainStrategy", Some("ForceIP"))?;
            }
        }
        root.insert("dns".into(), dns);
    }
    let mut direct = json!({"tag":DIRECT_TAG, "protocol":"freedom", "settings":{}});
    if let Some(tun) = tun {
        direct["streamSettings"]["sockopt"]["interface"] = json!(tun.physical_interface);
        let server = tun.dns_server_addr;
        let prefix = infrastructure_prefix(&selected.outbound, &outbounds)?;
        let tags = (format!("{prefix}-dns-out"), format!("{prefix}-dns-relay"));

        let intercept = |network: &str, tag: &str| {
            json!({
                "type":"field","inboundTag":[TUN_TAG],"ip":[server],"port":53,
                "network":network,"outboundTag":tag
            })
        };
        if let Some(profile) = profile {
            let (udp_handler, tcp_handler) = tags;
            let ports = profile
                .relay
                .as_ref()
                .filter(|p| p.udp != 0 && p.tcp != 0 && p.udp != p.tcp)
                .ok_or_else(|| bad_request("Missing profile DNS relay"))?;
            for (network, tag, port) in [
                ("udp", udp_handler, ports.udp),
                ("tcp", tcp_handler, ports.tcp),
            ] {
                rules.push(intercept(network, &tag));
                outbounds.push(
                    json!({"tag":tag, "protocol":"dns", "sendThrough":"127.0.0.1",
                    "settings":{"rules":[{"action":"direct"}],"rewriteAddress":"127.0.0.1",
                        "rewritePort":port,"rewriteNetwork":"udp"}}),
                );
            }
        } else {
            let (handler, relay) = tags;
            rules.push(intercept("tcp,udp", &handler));
            let mut outbound = json!({"tag":handler, "protocol":"dns", "settings":{
                "rules":[{"qType":"1,28","action":"hijack"},{"action":"direct"}]
            }});
            let settings = &mut outbound["settings"];
            if server != tun.dns_upstream {
                settings["rewriteAddress"] = json!(tun.dns_upstream);
            }
            if outbounds.iter().any(|o| {
                o["protocol"].as_str().is_some_and(|p| {
                    p.eq_ignore_ascii_case("http") || p.eq_ignore_ascii_case("socks")
                })
            }) {
                settings["rewriteNetwork"] = json!("tcp");
            }
            // Route other record types back through the selected portal too.
            outbound["streamSettings"] = json!({"sockopt":{"dialerProxy":relay}});
            outbounds.push(outbound);
            outbounds.push(json!({
                "tag":relay, "protocol":"loopback", "settings":{"inboundTag":DNS_UPSTREAM}
            }));
        }
    }
    if !selected.tcp_rules.is_empty() {
        use tp_contract::model::{TcpAction, TcpMatch};
        // Prefix selectors may match any outbound, including infrastructure.
        let prefix = infrastructure_prefix(&selected.outbound, &outbounds)?;
        for rule in &selected.tcp_rules {
            let mut field = json!({"type":"field","inboundTag":[tag],"network":"tcp"});
            match &rule.matcher {
                TcpMatch::Domains(domains) => field["domain"] = json!(domains),
                TcpMatch::BitTorrent => field["protocol"] = json!(["bittorrent"]),
            }
            match rule.action {
                TcpAction::Portal => {
                    let key = if selected.is_group() {
                        "balancerTag"
                    } else {
                        "outboundTag"
                    };
                    field[key] = route[key].clone();
                }
                TcpAction::Direct | TcpAction::DirectIp => {
                    // Managed DNS must never fall back to the system resolver.
                    if uses_xray_dns {
                        direct["streamSettings"]["sockopt"]["domainStrategy"] = json!("ForceIP");
                    } else if rule.action == TcpAction::DirectIp {
                        direct["streamSettings"]["sockopt"]["domainStrategy"] = json!("UseIP");
                    }
                    field["outboundTag"] = json!(DIRECT_TAG);
                }
                TcpAction::Block | TcpAction::BlockHttp => {
                    let response = if rule.action == TcpAction::BlockHttp {
                        "http"
                    } else {
                        "none"
                    };
                    let block = format!("{prefix}-block-{response}");
                    if !outbounds.iter().any(|o| o["tag"] == block) {
                        outbounds.push(json!({"tag":block,"protocol":"blackhole","settings":{"response":{"type":response}}}));
                    }
                    field["outboundTag"] = json!(block);
                }
            }
            rules.push(field);
        }
    }
    outbounds.push(direct);
    rules.push(route);
    root.insert("outbounds".into(), Value::Array(outbounds));
    root.entry("routing").or_insert_with(|| json!({}))["rules"] = Value::Array(rules);
    root["routing"]["domainStrategy"] = json!("IPIfNonMatch");
    serialize(root)
}

fn pinned_hosts(pins: &BTreeMap<String, Vec<IpAddr>>) -> Result<Value, ErrorBody> {
    let hosts = normalized_pins(pins)?
        .into_iter()
        .map(|(name, ips)| (format!("full:{name}"), json!(ips)))
        .collect();
    Ok(Value::Object(hosts))
}

/// Xray strips the final dot and folds case before looking up static hosts.
/// Preflight and the forwarder must reject the same conflicting aliases.
pub fn normalized_pins(
    pins: &BTreeMap<String, Vec<IpAddr>>,
) -> Result<BTreeMap<String, Vec<IpAddr>>, ErrorBody> {
    let mut hosts = BTreeMap::new();
    for (host, ips) in pins {
        let name = host.strip_suffix('.').unwrap_or(host).to_lowercase();
        if hosts
            .insert(name, ips.clone())
            .is_some_and(|old| old != *ips)
        {
            return Err(bad_request(
                "Conflicting addresses for the same proxy hostname",
            ));
        }
    }
    Ok(hosts)
}

// A balancer or health check can select any outbound by prefix. Pick an initial
// absent from both the runtime selectors and member tags, including fallback members.
fn infrastructure_prefix(profile: &Value, outbounds: &[Value]) -> Result<char, ErrorBody> {
    let selectors = [
        profile.pointer("/routing/balancers/0/selector"),
        profile.pointer("/observatory/subjectSelector"),
        profile.pointer("/burstObservatory/subjectSelector"),
    ];
    let used: BTreeSet<_> = selectors
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
        .chain(outbounds.iter().map(|o| &o["tag"]))
        .filter_map(|s| s.as_str()?.chars().next())
        .collect();
    ('a'..=char::MAX)
        .find(|c| c.is_alphanumeric() && !used.contains(c))
        .ok_or_else(|| bad_request("No available infrastructure tag prefix"))
}

// Preserve member tags so prefix selectors, regular expressions and weights keep Xray semantics.
// Only one group runs per core because the observatory is process-wide.
fn add_portal(
    root: &mut Map<String, Value>,
    outbounds: &mut Vec<Value>,
    spec: &OutboundSpec,
    inbound_tags: &[&str],
) -> Result<Value, ErrorBody> {
    let mut rule = json!({"type":"field","inboundTag":inbound_tags});
    if spec.is_group() {
        let profile = &spec.outbound;
        let members = profile["outbounds"]
            .as_array()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| bad_request("Missing balancer members"))?;
        let balancers = &profile["routing"]["balancers"];
        let tag = balancers[0]["tag"]
            .as_str()
            .ok_or_else(|| bad_request("Missing balancer tag"))?;
        rule["balancerTag"] = json!(tag);
        outbounds.extend_from_slice(members);
        root.insert("routing".into(), json!({"balancers": balancers}));
        if let Some(burst) = profile.get("burstObservatory") {
            // Xray sends connectivity checks directly when a member fails. Preserve the
            // provider setting in storage but never issue that request outside a proxy.
            let mut observer = burst.clone();
            observer["pingConfig"]["connectivity"] = json!("");
            root.insert("burstObservatory".into(), observer);
        } else if let Some(observer) = profile.get("observatory") {
            root.insert("observatory".into(), observer.clone());
        }
    } else {
        rule["outboundTag"] = json!(node_tag(&spec.node_id));
        outbounds.push(outbound_with_tag(spec)?);
    }
    Ok(rule)
}

// Xray merges differently cased objects in document order. Editing just
// the first match could let another object undo a pin or interface binding.
fn set_socket_option(
    mut object: &mut Value,
    option: &str,
    value: Option<&str>,
) -> Result<(), ErrorBody> {
    for name in ["streamSettings", "sockopt"] {
        let fields = object
            .as_object_mut()
            .ok_or_else(|| bad_request(format!("Expected an object containing {name}")))?;
        let mut keys = fields.keys().filter(|key| key.eq_ignore_ascii_case(name));
        let key = keys.next().map_or(name, String::as_str);
        if keys.next().is_some() || fields.keys().any(|key| key.contains(['ſ', 'K'])) {
            return Err(bad_request(format!("Ambiguous Xray {name} settings")));
        }
        if value.is_none() && fields.get(key).is_none_or(Value::is_null) {
            return Ok(());
        }
        object = fields.entry(key.to_owned()).or_insert(Value::Null);
        if object.is_null() {
            *object = json!({});
        }
    }
    let options = object
        .as_object_mut()
        .ok_or_else(|| bad_request("Expected a sockopt object"))?;
    if options.keys().any(|key| key.contains(['ſ', 'K'])) {
        return Err(bad_request("Ambiguous Xray socket options"));
    }
    options.retain(|key, _| !key.eq_ignore_ascii_case(option));
    if let Some(value) = value {
        options.insert(option.into(), json!(value));
    }
    Ok(())
}

/// Generate a temporary probe config with one SOCKS inbound per node. Each inbound tag routes to one
/// outbound, allowing independent probes without reconfiguration or restarts.
///
/// Return the configuration and a list of ports corresponding to outbounds in order.
pub fn generate_probe(
    outbounds: &[OutboundSpec],
    base_port: u16,
    interface: Option<&str>,
) -> Result<(String, Vec<u16>), ErrorBody> {
    if outbounds.is_empty() {
        return Err(bad_request(
            "Probe configuration requires at least one outbound",
        ));
    }
    if base_port == 0 {
        // Port zero lets the kernel choose. The caller needs to know the listening port.
        return Err(bad_request(
            "Probe base port cannot be 0 (the kernel would choose an unknown port)",
        ));
    }
    let count = u16::try_from(outbounds.len()).map_err(|_| {
        bad_request(format!(
            "Node count {} exceeds the range of available probe ports",
            outbounds.len()
        ))
    })?;
    // Validate the entire port range before generation to avoid partially covering nodes on overflow.
    base_port.checked_add(count - 1).ok_or_else(|| {
        bad_request(format!(
            "Probe port range exceeds u16: base_port={base_port}, nodes={count}"
        ))
    })?;

    if outbounds.len() > 1 && outbounds.iter().any(OutboundSpec::is_group) {
        return Err(bad_request("Probe a balancer in its own core"));
    }
    let mut root = Map::new();
    let mut inbounds = Vec::with_capacity(outbounds.len());
    let mut rules = Vec::with_capacity(outbounds.len());
    let mut ports = Vec::with_capacity(outbounds.len());
    let mut rendered = Vec::with_capacity(outbounds.len() + 1);

    for (index, spec) in outbounds.iter().enumerate() {
        let port = base_port + index as u16;
        let inbound_tag = format!("socks-{index}");
        ports.push(port);
        inbounds.push(json!({
            "tag": inbound_tag,
            "listen": "127.0.0.1",
            "port": port,
            "protocol": "socks",
            "settings": { "auth": "noauth", "udp": false, "userLevel": 0 }
        }));
        rules.push(add_portal(&mut root, &mut rendered, spec, &[&inbound_tag])?);
    }
    if let Some(interface) = interface {
        for outbound in &mut rendered {
            set_socket_option(outbound, "interface", Some(interface))?;
        }
    }
    rendered.push(json!({ "tag": DIRECT_TAG, "protocol": "freedom", "settings": {} }));

    // Only TTFB is needed during probes; suppress extra logging.
    root.insert("log".into(), log_section(LogLevel::Warn));
    root.insert("inbounds".into(), Value::Array(inbounds));
    root.insert("outbounds".into(), Value::Array(rendered));
    root.entry("routing").or_insert_with(|| json!({}))["rules"] = Value::Array(rules);
    root["routing"]["domainStrategy"] = json!("IPIfNonMatch");
    Ok((serialize(root)?, ports))
}

/// The helper passes the utun descriptor via XRAY_TUN_FD and owns all routes.
/// Bind both Xray's internal sockets and the direct outbound to the physical interface.
/// The global setting alone did not reliably prevent traffic looping back into the tunnel.
pub fn generate_tun(input: &TunConfigInputs) -> Result<String, ErrorBody> {
    validate_tun(input)?;

    let inbound = json!({
        "protocol": "tun",
        "settings": {
            "mtu": input.mtu, "userLevel": 0, "gateway": input.addresses, "dns": [input.dns_server_addr],
            "autoSystemRoutingTable": [], "autoOutboundsInterface": input.physical_interface
        },
        // TUN connections originate locally. A partial first packet could be dropped with Fast Open.
        "streamSettings": { "sockopt": { "tcpFastOpen": false } },
        "sniffing": { "enabled": true, "destOverride": ["http", "tls"] }
    });
    finish_session(
        inbound,
        input.api_listen,
        &input.selected,
        input.log_level,
        &input.dns,
        Some(input),
    )
}

fn validate_tun(input: &TunConfigInputs) -> Result<(), ErrorBody> {
    let Some(first_address) = input.addresses.first() else {
        return Err(bad_request(
            "TUN requires at least one CIDR address (for example 198.18.0.1/15)",
        ));
    };
    // Validate every address. An invalid later entry should fail here with its value instead of reaching
    // the core.
    for address in &input.addresses {
        cidr_host(address)?;
    }

    let gateway: IpAddr = input.gateway.trim().parse().map_err(|_| {
        bad_request(format!("Invalid TUN gateway IP: {}", input.gateway))
            .with_detail(json!({ "gateway": input.gateway.clone() }))
    })?;
    let expected = cidr_host(first_address)?;
    if gateway != expected {
        return Err(bad_request(format!(
            "TUN gateway must equal the first prefix's host address (expected {expected}, got {gateway})"
        ))
        .with_detail(json!({ "gateway": input.gateway.clone(), "address": first_address })));
    }

    if input.mtu < MTU_MIN {
        return Err(bad_request(format!(
            "TUN MTU {} is too small (minimum {MTU_MIN}, maximum 65535)",
            input.mtu
        ))
        .with_detail(json!({ "mtu": input.mtu })));
    }

    if input.physical_interface.trim().is_empty() {
        return Err(bad_request(
            "TUN mode requires a physical interface name to prevent direct traffic from looping through the tunnel",
        ));
    }

    Ok(())
}

/// Validate a CIDR and return the host portion, e.g. 198.18.0.1/15 yields 198.18.0.1.
///
/// Accept parseable addresses with a prefix of 0..=32 for IPv4 or 0..=128 for IPv6. The user can choose a
/// subnet other than the benchmarking range 198.18.0.0/15.
fn cidr_host(value: &str) -> Result<IpAddr, ErrorBody> {
    let invalid = || {
        bad_request(format!("Invalid TUN CIDR address: {value}"))
            .with_detail(json!({ "address": value }))
    };
    let Some((host, prefix)) = value.split_once('/') else {
        return Err(invalid());
    };
    let Ok(ip) = host.parse::<IpAddr>() else {
        return Err(invalid());
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return Err(invalid());
    };
    let max = if ip.is_ipv4() { 32 } else { 128 };
    if prefix > max {
        return Err(
            bad_request(format!("TUN prefix out of range: {value} (maximum /{max})"))
                .with_detail(json!({ "address": value })),
        );
    }
    Ok(ip)
}

/// `node-<id>`. The base64url ID contains no path separators.
pub fn node_tag(id: &NodeId) -> String {
    format!("{NODE_TAG_PREFIX}{id}")
}

fn outbound_with_tag(spec: &OutboundSpec) -> Result<Value, ErrorBody> {
    let mut object = match &spec.outbound {
        Value::Object(map) => map.clone(),
        _ => {
            return Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("Outbound for node {} is not a JSON object", spec.node_id),
            ))
        }
    };
    if !object.get("protocol").is_some_and(Value::is_string) {
        return Err(ErrorBody::new(
            ErrorCode::Internal,
            format!("Outbound for node {} has no protocol field", spec.node_id),
        ));
    }
    // Override the input tag so the generator and its callers always refer to the same canonical tag.
    object.insert("tag".into(), Value::String(node_tag(&spec.node_id)));
    Ok(Value::Object(object))
}

fn log_section(level: LogLevel) -> Value {
    // Xray logs DNS questions and answers at Info even with dnsLog disabled.
    // Access logs are independent of loglevel and can also contain destinations.
    let (level, access) = match level {
        LogLevel::Debug => ("debug", ""),
        LogLevel::Error => ("error", "none"),
        LogLevel::Info | LogLevel::Warn => ("warning", "none"),
    };
    json!({ "loglevel": level, "access": access, "error": "" })
}

/// Enable only StatsService. No client needs Handler, Logger or Routing; enabling them would unnecessarily
/// expand the API. Use identical stats configuration for proxy and TUN modes.
fn api_section() -> Value {
    json!({ "tag": API_TAG, "services": ["StatsService"] })
}

/// Shared policy section for stats in both modes.
fn policy_section() -> Value {
    json!({
        "levels": { "0": { "statsUserUplink": true, "statsUserDownlink": true } },
        // Enable all four switches so StatsService exposes both directions for inbounds and outbounds. A
        // missing direction would appear unsampled.
        "system": {
            "statsInboundUplink": true,
            "statsInboundDownlink": true,
            "statsOutboundUplink": true,
            "statsOutboundDownlink": true
        }
    })
}

fn validate_proxy(socks: SocketAddr, api: SocketAddr) -> Result<(), ErrorBody> {
    if !socks.ip().is_loopback() {
        return Err(bad_request(format!(
            "SOCKS inbound must listen on loopback, got {socks}"
        ))
        .with_detail(json!({ "listen_socks": socks })));
    }
    let expected = socks
        .port()
        .checked_add(1)
        .ok_or_else(|| bad_request("SOCKS port 65535 leaves no port available for the API"))?;
    if api.port() != expected {
        return Err(bad_request(format!(
            "API port must equal SOCKS port + 1 (expected {expected}, got {})",
            api.port()
        ))
        .with_detail(json!({
            "listen_socks": socks,
            "api_listen": api,
        })));
    }
    Ok(())
}

/// Pretty-print JSON so the saved configuration is readable for diagnostics.
fn serialize(root: Map<String, Value>) -> Result<String, ErrorBody> {
    serde_json::to_string_pretty(&Value::Object(root)).map_err(|err| {
        ErrorBody::new(
            ErrorCode::Internal,
            format!("Cannot serialize generated configuration: {err}"),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn spec(id: &str, protocol: &str) -> OutboundSpec {
        OutboundSpec {
            node_id: NodeId::new(id),
            sniffing: None,
            tcp_rules: Vec::new(),
            outbound: json!({
                "protocol": protocol,
                "settings": { "vnext": [{ "address": "a.example.com", "port": 443, "users": [{ "id": "u", "encryption": "none" }] }] },
                "streamSettings": { "network": "tcp", "security": "none" }
            }),
        }
    }

    fn inputs(selected: OutboundSpec) -> ConfigInputs {
        ConfigInputs {
            dns: SessionDns::default(),
            listen_socks: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1080),
            api_listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1081),
            selected,
            log_level: LogLevel::Info,
        }
    }

    #[test]
    fn both_modes_route_only_session_traffic_to_the_selected_node() {
        let node = spec("bm9kZS0x", "vless");
        let proxy: Value = serde_json::from_str(&generate(&inputs(node.clone())).unwrap()).unwrap();
        let tun = tun_config(&tun_inputs(node.clone()));
        let target = node_tag(&node.node_id);
        assert!(proxy["inbounds"][0].get("sniffing").is_none());
        assert!(proxy.get("dns").is_none());
        assert_eq!(
            tun["dns"],
            json!({"servers":["tcp://1.1.1.1:53"],"tag":"dns-upstream"})
        );
        assert_eq!(
            outbound(&tun, "freedom")["streamSettings"]["sockopt"]["interface"],
            "en0"
        );

        for (config, tag) in [(proxy, SOCKS_TAG), (tun, TUN_TAG)] {
            let inbounds = config["inbounds"].as_array().unwrap();
            assert_eq!(inbounds.len(), 2);
            assert_eq!(inbounds[0]["tag"], tag);
            assert_eq!(
                inbounds[1],
                json!({
                    "tag": API_TAG, "protocol": "dokodemo-door", "listen": "127.0.0.1",
                    "port": 1081, "settings": {"address":"127.0.0.1"}
                })
            );
            assert_eq!(config["api"]["services"], json!(["StatsService"]));
            assert_eq!(config["stats"], json!({}));
            for key in [
                "statsInboundUplink",
                "statsInboundDownlink",
                "statsOutboundUplink",
                "statsOutboundDownlink",
            ] {
                assert_eq!(config["policy"]["system"][key], true, "{key}");
            }
            let outbounds = config["outbounds"].as_array().unwrap();
            assert_eq!(outbounds.len(), if tag == TUN_TAG { 4 } else { 2 });
            assert_eq!(outbounds[0]["tag"], target);
            assert_eq!(outbounds[0]["protocol"], "vless");
            assert_eq!(outbound(&config, "freedom")["tag"], DIRECT_TAG);
            let rules = config["routing"]["rules"].as_array().unwrap();
            assert_eq!(
                rules[0],
                json!({"type":"field","inboundTag":[API_TAG],"outboundTag":API_TAG})
            );
            let sources = if tag == TUN_TAG {
                assert_eq!(rules.len(), 3);
                assert_eq!(
                    rules[1],
                    json!({"type":"field","inboundTag":[TUN_TAG],
                    "network":"tcp,udp","ip":["1.1.1.1"],"port":53,"outboundTag":outbound(&config, "dns")["tag"]})
                );
                json!([TUN_TAG, "dns-upstream"])
            } else {
                assert_eq!(rules.len(), 2);
                json!([SOCKS_TAG])
            };
            assert_eq!(
                rules.last().unwrap(),
                &json!({"type":"field","inboundTag":sources,"outboundTag":target})
            );
        }
    }

    #[test]
    fn literal_socks_portal_uses_profile_dns_for_named_udp_relays() {
        let mut input = inputs(spec("relay", "socks"));
        input.selected.outbound["settings"] =
            json!({"servers":[{"address":"127.0.0.1","port":1081}]});
        input.selected.outbound["streamSettings"]["sockopt"] = json!({"domainStrategy":"UseIP"});
        let strategy = |input: &ConfigInputs| {
            let config: Value = serde_json::from_str(&generate(input).unwrap()).unwrap();
            config["outbounds"][0]["streamSettings"]["sockopt"]["domainStrategy"].clone()
        };
        assert_eq!(strategy(&input), "UseIP");
        input.dns.profile = Some(ProfileDns {
            internal_tcp_port: 10300,
            relay: None,
            destinations: vec![DohDestination {
                socket: "/tmp/example.sock".into(),
                host: "one.test".into(),
                port: 443,
            }],
        });
        assert_eq!(strategy(&input), "ForceIP");
    }

    #[test]
    fn wrong_api_port_is_refused_instead_of_guessed() {
        let mut input = inputs(spec("a", "vless"));
        input.api_listen = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9999);
        let err = generate(&input).expect_err("wrong API port must fail");
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
        assert!(err.message.contains("SOCKS port + 1"), "{err:?}");
    }

    #[test]
    fn non_loopback_listen_is_refused() {
        let mut input = inputs(spec("a", "vless"));
        input.listen_socks = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 1080);
        let err = generate(&input).expect_err("non-loopback address must be rejected");
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
    }

    #[test]
    fn probe_gives_one_port_per_node_routed_to_its_own_tag() {
        let specs = vec![spec("a", "vless"), spec("b", "trojan")];
        let (text, ports) =
            generate_probe(&specs, 21000, Some("lo0")).expect("generate probe configuration");
        assert_eq!(ports, vec![21000, 21001]);
        let config: Value = serde_json::from_str(&text).expect("JSON");

        for outbound in &config["outbounds"].as_array().unwrap()[..2] {
            assert_eq!(outbound["streamSettings"]["sockopt"]["interface"], "lo0");
        }
        assert!(specs[0].outbound["streamSettings"]["sockopt"]["interface"].is_null());
        let inbounds = config["inbounds"].as_array().expect("inbounds");
        assert_eq!(inbounds.len(), 2);
        assert_eq!(inbounds[0]["port"], json!(21000));
        assert_eq!(inbounds[0]["tag"], json!("socks-0"));
        assert_eq!(inbounds[1]["tag"], json!("socks-1"));

        let rules = config["routing"]["rules"].as_array().expect("rules");
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0]["inboundTag"], json!(["socks-0"]));
        assert_eq!(rules[0]["outboundTag"], json!(node_tag(&specs[0].node_id)));
        assert_eq!(rules[1]["outboundTag"], json!(node_tag(&specs[1].node_id)));
    }

    #[test]
    fn probe_refuses_overflow_and_empty_input() {
        assert!(generate_probe(&[], 20000, None).is_err());
        let specs = vec![spec("a", "vless"), spec("b", "trojan")];
        let err = generate_probe(&specs, 65535, None).expect_err("port overflow must fail");
        assert_eq!(err.code, ErrorCode::InvalidRequest, "{err:?}");
    }

    #[test]
    fn log_level_is_translated_to_what_xray_accepts() {
        let mut input = inputs(spec("a", "vless"));
        input.log_level = LogLevel::Warn;
        let config: Value =
            serde_json::from_str(&generate(&input).expect("generate")).expect("JSON");
        assert_eq!(config["log"]["loglevel"], json!("warning"));
    }

    // ---- TUN ----

    fn tun_inputs(selected: OutboundSpec) -> TunConfigInputs {
        TunConfigInputs {
            dns: SessionDns::default(),
            api_listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1081),
            selected,
            log_level: LogLevel::Info,
            addresses: vec!["198.18.0.1/15".to_string()],
            gateway: "198.18.0.1".to_string(),
            mtu: 1500,
            dns_server_addr: [1, 1, 1, 1].into(),
            dns_upstream: [1, 1, 1, 1].into(),
            physical_interface: "en0".to_string(),
        }
    }

    fn tun_config(input: &TunConfigInputs) -> Value {
        serde_json::from_str(&generate_tun(input).expect("generate TUN configuration"))
            .expect("valid JSON")
    }

    #[test]
    fn query_and_access_logs_require_debug() {
        for (level, expected, access) in [
            (LogLevel::Info, "warning", "none"),
            (LogLevel::Warn, "warning", "none"),
            (LogLevel::Error, "error", "none"),
            (LogLevel::Debug, "debug", ""),
        ] {
            let log = log_section(level);
            assert_eq!(log["loglevel"], expected);
            assert_eq!(log["access"], access);
        }
    }

    fn outbound<'a>(config: &'a Value, protocol: &str) -> &'a Value {
        config["outbounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["protocol"] == protocol)
            .unwrap()
    }

    fn tun_inbound(config: &Value) -> &Value {
        config["inbounds"]
            .as_array()
            .expect("inbounds")
            .iter()
            .find(|i| i["tag"] == json!(TUN_TAG))
            .expect("TUN inbound")
    }

    /// Field names and types must match Xray's infra/conf/tun.go.
    ///
    /// Verify array types for gateway and dns and the camelCase field names. A scalar gateway such as
    /// "198.18.0.1" might pass local tests yet fail when Xray reads the configuration.
    #[test]
    fn tun_settings_match_the_xray_schema() {
        let config = tun_config(&tun_inputs(spec("bm9kZS0x", "vless")));
        let tun = tun_inbound(&config);

        assert_eq!(tun["protocol"], json!("tun"));
        assert_eq!(tun["settings"]["mtu"], json!(1500));
        assert_eq!(tun["settings"]["userLevel"], json!(0));
        assert_eq!(tun["settings"]["gateway"], json!(["198.18.0.1/15"]));
        assert_eq!(tun["settings"]["dns"], json!(["1.1.1.1"]));
        // Explicitly emit an empty array. The helper manages system routes.
        assert_eq!(tun["settings"]["autoSystemRoutingTable"], json!([]));
        assert_eq!(tun["settings"]["autoOutboundsInterface"], json!("en0"));
        assert_eq!(
            tun["streamSettings"]["sockopt"]["tcpFastOpen"],
            json!(false)
        );
        assert_eq!(tun["sniffing"]["enabled"], json!(true));
        assert_eq!(tun["sniffing"]["destOverride"], json!(["http", "tls"]));

        // Let the kernel choose a free interface name. Pass the descriptor via XRAY_TUN_FD.
        assert!(
            tun["settings"].get("name").is_none(),
            "utun name must not be hardcoded"
        );
        assert!(
            tun["settings"].get("fd").is_none(),
            "pass the fd only via the environment"
        );
    }

    #[test]
    fn tun_uses_resolved_ips_without_changing_transport_identity() {
        let mut input = tun_inputs(spec("node", "vless"));
        input.selected.outbound["streamSettings"] = json!({
            "security": "reality",
            "realitySettings": {"serverName": "cover.example.com"},
            "sockopt": {"tcpFastOpen": false}
        });
        input.dns.pins.insert(
            "A.Example.COM.".into(),
            vec!["192.0.2.1".parse().unwrap(), "2001:db8::1".parse().unwrap()],
        );
        let mut expected = outbound_with_tag(&input.selected).unwrap();
        input.selected.outbound["streamSettings"]["sockopt"]["domainstrategy"] = json!("AsIs");
        let config = tun_config(&input);
        assert_eq!(
            config["dns"]["hosts"],
            json!({"full:a.example.com": ["192.0.2.1", "2001:db8::1"]})
        );
        expected["streamSettings"]["sockopt"]["domainStrategy"] = json!("ForceIP");
        assert_eq!(config["outbounds"][0], expected);

        input.selected.outbound["streamSettings"]["sockopt"] = json!("invalid");
        assert!(generate_tun(&input).is_err());
    }

    #[test]
    fn tcp_proxies_require_tcp_for_both_dns_paths() {
        for protocol in ["http", "socks"] {
            let mut input = tun_inputs(spec("node", protocol));
            let backup = json!({"tag":"backup","protocol":protocol,"settings":{"servers":[{"address":"127.0.0.1","port":8080}]}});
            input.selected.outbound = backup.clone();
            let single = tun_config(&input);
            input.selected.outbound = json!({
                "outbounds":[{"tag":"pool-1","protocol":"vless"},backup],
                "routing":{"balancers":[{"tag":"auto","selector":["pool-"],"fallbackTag":"backup"}]}
            });
            for config in [single, tun_config(&input)] {
                assert_eq!(config["dns"]["servers"], json!(["tcp://1.1.1.1:53"]));
                assert_eq!(
                    outbound(&config, "dns")["settings"]["rewriteNetwork"],
                    "tcp"
                );
                assert_eq!(tun_inbound(&config)["settings"]["dns"], json!(["1.1.1.1"]));
            }
        }
    }

    #[test]
    fn probe_and_tunnel_reject_ambiguous_socket_settings() {
        for settings in [
            json!({"streamSettings":{},"StreamSettings":{}}),
            json!({"streamSettings":{"SockOpt":{},"sockopt":{"interface":"other"}}}),
            json!({"streamSettings":{"socKopt":{"interface":"other"}}}),
            json!({"streamSettings":{"sockopt":{"domainſtrategy":"AsIs"}}}),
        ] {
            let mut node = spec("node", "vless");
            node.outbound
                .as_object_mut()
                .unwrap()
                .extend(settings.as_object().unwrap().clone());
            assert!(tp_subs::tunnel_hosts(&node.outbound).is_err());
            assert!(generate_probe(std::slice::from_ref(&node), 21000, Some("lo0")).is_err());
            assert!(generate_tun(&tun_inputs(node)).is_err());
        }
    }

    #[test]
    fn ip_endpoint_drops_inert_strategy_only_in_the_tunnel() {
        let mut node = spec("node", "vless");
        node.outbound["settings"]["vnext"][0]["address"] = json!("192.0.2.1");
        node.outbound["streamSettings"]["SockOpt"] =
            json!({"ADDRESSPORTSTRATEGY":"unknown","tcpFastOpen":true});
        assert!(tp_subs::tunnel_hosts(&node.outbound).is_ok());
        let input = tun_inputs(node);
        let config = tun_config(&input);
        assert_eq!(
            config["outbounds"][0]["streamSettings"]["SockOpt"],
            json!({"tcpFastOpen":true})
        );
        assert_eq!(
            input.selected.outbound["streamSettings"]["SockOpt"]["ADDRESSPORTSTRATEGY"],
            "unknown"
        );
    }

    #[test]
    fn aliases_must_pin_the_same_addresses() {
        let ip = IpAddr::from([192, 0, 2, 1]);
        let mut pins = BTreeMap::from([
            ("Server.test.".into(), vec![ip]),
            ("server.test".into(), vec![ip]),
        ]);
        assert_eq!(
            pinned_hosts(&pins).unwrap(),
            json!({"full:server.test":[ip]})
        );
        pins.insert("server.test".into(), vec![[192, 0, 2, 2].into()]);
        assert!(pinned_hosts(&pins).is_err());
    }

    #[test]
    fn tcp_routes_follow_control_rules_and_leave_dns_udp_and_probes_alone() {
        use tp_contract::model::{TcpAction, TcpMatch, TcpRule};
        let mut selected = spec("example", "vless");
        selected.tcp_rules = [TcpAction::BlockHttp, TcpAction::DirectIp]
            .map(|action| TcpRule {
                action,
                matcher: TcpMatch::Domains(vec!["full:one.test".into()]),
            })
            .into();
        let mut input = tun_inputs(selected.clone());
        input.dns.profile = Some(ProfileDns {
            internal_tcp_port: 12211,
            relay: Some(RelayPorts {
                tcp: 11211,
                udp: 11212,
            }),
            destinations: vec![DohDestination {
                socket: "/tmp/synthetic.sock".into(),
                host: "one.test".into(),
                port: 443,
            }],
        });
        let config = tun_config(&input);
        let rules = config["routing"]["rules"].as_array().unwrap();
        assert_eq!(rules.len(), 6);
        assert_eq!(rules[0]["outboundTag"], "api");
        for rule in &rules[1..3] {
            assert_eq!(rule["port"], 53);
        }
        for rule in &rules[3..5] {
            assert_eq!(rule["network"], "tcp");
            assert_eq!(rule["inboundTag"], json!(["tun-in"]));
        }
        assert_eq!(rules[4]["outboundTag"], "direct");
        assert_eq!(rules[5]["inboundTag"], json!(["tun-in", "doh-0"]));
        assert_eq!(rules[5]["outboundTag"], node_tag(&selected.node_id));
        let direct = outbound(&config, "freedom");
        assert_eq!(
            direct["streamSettings"]["sockopt"],
            json!({"interface":"en0","domainStrategy":"ForceIP"})
        );
        let (probe, _) = generate_probe(&[selected], 19000, None).unwrap();
        assert!(!probe.contains("full:one.test"));
        assert!(!probe.contains("blackhole"));
    }

    #[test]
    fn tunnel_dns_never_becomes_a_group_member_or_probe_target() {
        let member = |tag: &str| {
            json!({"tag":tag,"protocol":"trojan","settings":{"servers":[
            {"address":"192.0.2.1","port":443,"password":"test"}]}})
        };
        let profile = json!({
            "outbounds":[member("pool-1"), member("c-dns-out")],
            "routing":{"balancers":[{"tag":"auto","selector":["pool-","a-"],"fallbackTag":"c-dns-out"}],
                "rules":[{"network":"tcp,udp","balancerTag":"auto"}]},
            "observatory":{"subjectSelector":["pool-","b-"],"probeURL":"https://probe.test/"}
        });
        let node = tp_subs::parse(profile.to_string()).unwrap().nodes.remove(0);
        let config = tun_config(&tun_inputs(OutboundSpec {
            node_id: node.id,
            outbound: node.outbound,
            sniffing: node.sniffing,
            tcp_rules: Vec::new(),
        }));
        let handler = outbound(&config, "dns");
        let relay = outbound(&config, "loopback");
        for outbound in [handler, relay] {
            let tag = outbound["tag"].as_str().unwrap();
            assert!(!tag.starts_with("a-") && !tag.starts_with("b-"));
            assert_ne!(tag, "c-dns-out");
        }
        assert_eq!(config["routing"]["rules"][1]["outboundTag"], handler["tag"]);
        assert_eq!(
            handler["streamSettings"]["sockopt"]["dialerProxy"],
            relay["tag"]
        );
        assert_eq!(relay["settings"]["inboundTag"], config["dns"]["tag"]);
    }

    /// Every invalid input must return InvalidRequest rather than produce a configuration the core will
    /// reject.
    #[test]
    fn tun_refuses_invalid_inputs() {
        let node = spec("a", "vless");

        let mut input = tun_inputs(node.clone());
        input.addresses.clear();
        assert_eq!(
            generate_tun(&input)
                .expect_err("empty address list must be rejected")
                .code,
            ErrorCode::InvalidRequest
        );

        let mut input = tun_inputs(node.clone());
        input.addresses = vec!["198.18.0.1/15".into(), "garbage".into()];
        assert_eq!(
            generate_tun(&input)
                .expect_err("any invalid address must be rejected")
                .code,
            ErrorCode::InvalidRequest
        );

        let mut input = tun_inputs(node.clone());
        input.addresses = vec!["198.18.0.1/33".into()];
        assert_eq!(
            generate_tun(&input)
                .expect_err("out-of-range prefix must be rejected")
                .code,
            ErrorCode::InvalidRequest
        );

        let mut input = tun_inputs(node.clone());
        input.gateway = "not-an-ip".into();
        assert_eq!(
            generate_tun(&input)
                .expect_err("gateway must be an IP")
                .code,
            ErrorCode::InvalidRequest
        );

        let mut input = tun_inputs(node.clone());
        input.gateway = "198.18.0.9".into();
        assert_eq!(
            generate_tun(&input)
                .expect_err("gateway must match the first address")
                .code,
            ErrorCode::InvalidRequest
        );

        let mut input = tun_inputs(node.clone());
        input.mtu = 1000;
        assert_eq!(
            generate_tun(&input)
                .expect_err("undersized MTU must be rejected")
                .code,
            ErrorCode::InvalidRequest
        );

        let mut input = tun_inputs(node.clone());
        input.physical_interface = "   ".into();
        assert_eq!(
            generate_tun(&input)
                .expect_err("missing physical interface must be rejected")
                .code,
            ErrorCode::InvalidRequest
        );

        let mut input = tun_inputs(node.clone());
        input.api_listen = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 1081);
        assert_eq!(
            generate_tun(&input)
                .expect_err("non-loopback API must be rejected")
                .code,
            ErrorCode::InvalidRequest
        );
    }
}
