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

use std::collections::BTreeMap;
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

/// Minimum MTU. Smaller values, such as 576, can fragment handshakes and make transfers fail after
/// connection. u16 supplies the upper bound of 65535.
const MTU_MIN: u16 = 1200;

/// A single proxy outbound or a complete group with profile-local member tags.
#[derive(Clone, Debug, PartialEq)]
pub struct OutboundSpec {
    pub node_id: NodeId,
    pub outbound: Value,
    pub sniffing: Option<Value>,
}

impl OutboundSpec {
    pub fn is_group(&self) -> bool {
        self.outbound.get("protocol").is_none() && self.outbound.get("outbounds").is_some()
    }
}

/// All inputs for generate. The daemon derives api_listen as the SOCKS port plus one, so users cannot
/// accidentally configure inconsistent ports.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigInputs {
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
    /// Loopback address for the API inbound used by StatsService.
    pub api_listen: SocketAddr,
    pub selected: OutboundSpec,
    /// Session-local DNS answers for proxy hostnames, resolved before changing routes.
    pub proxy_dns: BTreeMap<String, Vec<IpAddr>>,
    pub log_level: LogLevel,
    /// TUN addresses such as ["198.18.0.1/15"], written to Xray's gateway field.
    pub addresses: Vec<String>,
    /// utun gateway: the host portion of `addresses[0]`, for example 198.18.0.1.
    pub gateway: String,
    pub mtu: u16,
    /// Tunnel DNS sentinel, for example 198.18.0.2. Omit dns when empty.
    pub dns_server_addr: String,
    /// Physical interface name, for example en0. Bind outgoing sockets to it to prevent route loops.
    pub physical_interface: String,
}

/// Generate the main proxy-mode configuration.
pub fn generate(input: &ConfigInputs) -> Result<String, ErrorBody> {
    let socks = validate_socks(input.listen_socks)?;
    let api = validate_api(input.listen_socks, input.api_listen)?;

    let mut root = Map::new();
    root.insert("log".into(), log_section(input.log_level));
    root.insert("api".into(), api_section());
    root.insert("stats".into(), json!({}));
    root.insert("policy".into(), policy_section());
    root.insert(
        "inbounds".into(),
        json!([
            {
                "tag": SOCKS_TAG,
                "listen": socks.ip().to_string(),
                "port": socks.port(),
                "protocol": "socks",
                // Xray also accepts HTTP proxy requests on this loopback SOCKS port.
                "settings": { "auth": "noauth", "udp": true, "userLevel": 0 }
            },
            {
                "tag": API_TAG,
                "listen": api.ip().to_string(),
                "port": api.port(),
                "protocol": "dokodemo-door",
                "settings": { "address": api.ip().to_string() }
            }
        ]),
    );
    finish_session(root, &input.selected, SOCKS_TAG, None)
}

fn finish_session(
    mut root: Map<String, Value>,
    selected: &OutboundSpec,
    inbound: &str,
    tun: Option<&TunConfigInputs>,
) -> Result<String, ErrorBody> {
    if let Some(sniffing) = &selected.sniffing {
        root["inbounds"][0]["sniffing"] = sniffing.clone();
    }
    let mut outbounds = Vec::new();
    let api = json!({"type":"field", "inboundTag":[API_TAG], "outboundTag":API_TAG});
    let route = add_portal(&mut root, &mut outbounds, selected, inbound)?;
    let mut direct = json!({"tag":DIRECT_TAG, "protocol":"freedom", "settings":{}});
    if let Some(tun) = tun {
        socket_options(&mut direct)?["interface"] = json!(tun.physical_interface);
        if !tun.proxy_dns.is_empty() {
            // Preserve the original transport and TLS names. Only the dialer uses the pinned IPs.
            for proxy in &mut outbounds {
                socket_options(proxy)?["domainStrategy"] = json!("ForceIP");
            }
            let hosts: Map<_, _> = tun
                .proxy_dns
                .iter()
                .map(|(host, ips)| (format!("full:{host}"), json!(ips)))
                .collect();
            root.insert("dns".into(), json!({"hosts": hosts}));
        }
    }
    outbounds.push(direct);
    root.insert("outbounds".into(), Value::Array(outbounds));
    root.entry("routing").or_insert_with(|| json!({}))["rules"] = json!([api, route]);
    root["routing"]["domainStrategy"] = json!("IPIfNonMatch");
    serialize(root)
}

// Preserve member tags so prefix selectors, regular expressions and weights keep Xray semantics.
// Only one group runs per core because the observatory is process-wide.
fn add_portal(
    root: &mut Map<String, Value>,
    outbounds: &mut Vec<Value>,
    spec: &OutboundSpec,
    inbound: &str,
) -> Result<Value, ErrorBody> {
    let mut rule = json!({"type":"field","inboundTag":[inbound]});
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

fn socket_options(proxy: &mut Value) -> Result<&mut Value, ErrorBody> {
    let stream = &mut proxy["streamSettings"];
    if !stream.is_null() && !stream.is_object() {
        return Err(bad_request("Expected a streamSettings object"));
    }
    let sockopt = &mut stream["sockopt"];
    if !sockopt.is_null() && !sockopt.is_object() {
        return Err(bad_request("Expected a sockopt object"));
    }
    Ok(sockopt)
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
        rules.push(add_portal(&mut root, &mut rendered, spec, &inbound_tag)?);
    }
    if let Some(interface) = interface {
        for outbound in &mut rendered {
            socket_options(outbound)?["interface"] = json!(interface);
        }
    }
    rendered.push(json!({ "tag": DIRECT_TAG, "protocol": "freedom", "settings": {} }));

    // Only TTFB is needed during probes; suppress extra logging.
    root.insert(
        "log".into(),
        json!({ "loglevel": "warning", "access": "", "error": "" }),
    );
    root.insert("inbounds".into(), Value::Array(inbounds));
    root.insert("outbounds".into(), Value::Array(rendered));
    root.entry("routing").or_insert_with(|| json!({}))["rules"] = Value::Array(rules);
    root["routing"]["domainStrategy"] = json!("IPIfNonMatch");
    Ok((serialize(root)?, ports))
}

/// Generate a native TUN and API inbound, a selected-node outbound, and direct.
///
/// # Passing the utun fd
///
/// The privileged helper opens the descriptor. Xray on macOS/Linux can receive an externally provided fd
/// via XRAY_TUN_FD. A descriptor number is process-specific and does not belong in the configuration file.
///
/// # Empty autoSystemRoutingTable
///
/// The helper snapshots and rolls back interface and route changes. Emit an explicit empty array to
/// indicate that the core should skip configuring addresses and routes itself.
///
/// # Preventing route loops
///
/// Once the helper installs routes through utun, the core's own direct traffic, including upstream DNS
/// queries, can loop back into the tunnel. Two settings address this:
///
/// Set settings.autoOutboundsInterface to the physical interface for outbound sockets and internal DNS.
/// Also set streamSettings.sockopt.interface explicitly on direct: upstream tests found the global binding
/// alone did not always take effect.
///
/// Use the Xray infra/conf/tun.go field names and types. gateway and dns are arrays, while
/// autoSystemRoutingTable and autoOutboundsInterface use camelCase. Wrong types, such as a string gateway,
/// can prevent startup.
pub fn generate_tun(input: &TunConfigInputs) -> Result<String, ErrorBody> {
    validate_tun(input)?;

    let api = input.api_listen;

    // TUN inbound settings must match Xray's keys and types.
    let mut tun_settings = Map::new();
    tun_settings.insert("mtu".into(), json!(input.mtu));
    // userLevel matches the key in policy.levels. Level 0 is the only configured policy.
    tun_settings.insert("userLevel".into(), json!(0));
    // The gateway array contains CIDR prefixes assigned to the interface, rather than next hops. macOS uses
    // the first IPv4 prefix.
    tun_settings.insert(
        "gateway".into(),
        Value::Array(input.addresses.iter().cloned().map(Value::String).collect()),
    );
    if !input.dns_server_addr.trim().is_empty() {
        // The dns field takes effect on Windows. macOS ignores it and uses the system DNS set by the
        // helper.
        tun_settings.insert(
            "dns".into(),
            Value::Array(vec![Value::String(input.dns_server_addr.clone())]),
        );
    }
    // Explicit empty array: the helper owns the routes.
    tun_settings.insert("autoSystemRoutingTable".into(), json!([]));
    tun_settings.insert(
        "autoOutboundsInterface".into(),
        Value::String(input.physical_interface.clone()),
    );

    let mut root = Map::new();
    root.insert("log".into(), log_section(input.log_level));
    root.insert("api".into(), api_section());
    root.insert("stats".into(), json!({}));
    root.insert("policy".into(), policy_section());
    root.insert(
        "inbounds".into(),
        json!([
            {
                "tag": TUN_TAG,
                "protocol": "tun",
                "settings": Value::Object(tun_settings),
                // Disable tcpFastOpen: TUN connections originate locally and cannot reuse a handshake. A
                // partial first packet could be dropped silently.
                "streamSettings": { "sockopt": { "tcpFastOpen": false } },
                // Sniff domain names so rules can match domains in addition to IPs.
                "sniffing": { "enabled": true, "destOverride": ["http", "tls"] }
            },
            {
                "tag": API_TAG,
                "listen": api.ip().to_string(),
                "port": api.port(),
                "protocol": "dokodemo-door",
                "settings": { "address": api.ip().to_string() }
            }
        ]),
    );
    finish_session(root, &input.selected, TUN_TAG, Some(input))
}

/// Validate all TUN inputs before generation. Return InvalidRequest with the offending input instead of a
/// less specific core parse error.
///
/// TUN has no SOCKS inbound, so the port-offset requirement in [`validate_api`] does not apply. The
/// unauthenticated API must still bind only to loopback.
fn validate_tun(input: &TunConfigInputs) -> Result<(), ErrorBody> {
    if !input.api_listen.ip().is_loopback() {
        return Err(bad_request(format!(
            "API inbound must listen on loopback, got {}",
            input.api_listen
        ))
        .with_detail(json!({ "api_listen": input.api_listen.to_string() })));
    }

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

    let dns = input.dns_server_addr.trim();
    if !dns.is_empty() && dns.parse::<IpAddr>().is_err() {
        return Err(
            bad_request(format!("Invalid tunnel DNS sentinel IP: {dns}"))
                .with_detail(json!({ "dns_server_addr": input.dns_server_addr.clone() })),
        );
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
    // Empty access and error strings direct output to stdout/stderr for the daemon to capture as line
    // events.
    json!({ "loglevel": xray_log_level(level), "access": "", "error": "" })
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

/// Translate the wire log level warn to Xray's required value warning. The core rejects warn.
fn xray_log_level(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Error => "error",
        LogLevel::Warn => "warning",
        LogLevel::Info => "info",
        LogLevel::Debug => "debug",
    }
}

fn validate_socks(addr: SocketAddr) -> Result<SocketAddr, ErrorBody> {
    if !addr.ip().is_loopback() {
        // The unauthenticated inbound serves local clients only. Non-loopback binding would expose the
        // user's proxy to the LAN.
        return Err(
            bad_request(format!("SOCKS inbound must listen on loopback, got {addr}"))
                .with_detail(json!({ "listen_socks": addr.to_string() })),
        );
    }
    Ok(addr)
}

fn validate_api(socks: SocketAddr, api: SocketAddr) -> Result<SocketAddr, ErrorBody> {
    if !api.ip().is_loopback() {
        return Err(
            bad_request(format!("API inbound must listen on loopback, got {api}"))
                .with_detail(json!({ "api_listen": api.to_string() })),
        );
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
            "listen_socks": socks.to_string(),
            "api_listen": api.to_string(),
        })));
    }
    Ok(api)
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
            outbound: json!({
                "protocol": protocol,
                "settings": { "vnext": [{ "address": "a.example.com", "port": 443, "users": [{ "id": "u", "encryption": "none" }] }] },
                "streamSettings": { "network": "tcp", "security": "none" }
            }),
        }
    }

    fn inputs(selected: OutboundSpec) -> ConfigInputs {
        ConfigInputs {
            listen_socks: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1080),
            api_listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1081),
            selected,
            log_level: LogLevel::Info,
        }
    }

    /// Verify the correspondence between the SOCKS rule, outbound tag and NodeId.
    #[test]
    fn socks_route_points_at_the_only_node_outbound_with_matching_id() {
        let node = spec("bm9kZS0x", "vless");
        let config: Value =
            serde_json::from_str(&generate(&inputs(node.clone())).expect("generate"))
                .expect("valid JSON");

        let outbounds = config["outbounds"].as_array().expect("outbounds array");
        assert_eq!(outbounds.len(), 2);
        let node_tag_value = node_tag(&node.node_id);
        assert_eq!(outbounds[0]["tag"], json!(node_tag_value));
        assert_eq!(outbounds[0]["protocol"], json!("vless"));
        assert_eq!(outbounds[1]["tag"], json!(DIRECT_TAG));

        let rules = config["routing"]["rules"].as_array().expect("rules");
        assert_eq!(rules.len(), 2);
        let socks_rule = rules
            .iter()
            .find(|r| r["inboundTag"] == json!([SOCKS_TAG]))
            .expect("SOCKS rule");
        assert_eq!(socks_rule["outboundTag"], json!(node_tag_value));

        // Exactly one node-<id> tag exists and it belongs to the selected node.
        let node_tags: Vec<&str> = outbounds
            .iter()
            .filter_map(|o| o["tag"].as_str())
            .filter(|t| t.starts_with(NODE_TAG_PREFIX))
            .collect();
        assert_eq!(node_tags, vec![node_tag_value.as_str()]);
        assert!(config["inbounds"]
            .as_array()
            .expect("inbounds")
            .iter()
            .any(|i| i["tag"] == json!(SOCKS_TAG)));
    }

    #[test]
    fn stats_and_api_are_wired_for_real_counters() {
        let config: Value =
            serde_json::from_str(&generate(&inputs(spec("a", "vless"))).expect("generate"))
                .expect("JSON");
        assert_eq!(config["stats"], json!({}));
        assert_eq!(config["api"]["services"], json!(["StatsService"]));
        let api_inbound = config["inbounds"]
            .as_array()
            .expect("inbounds")
            .iter()
            .find(|i| i["tag"] == json!(API_TAG))
            .expect("API inbound");
        assert_eq!(api_inbound["protocol"], json!("dokodemo-door"));
        assert_eq!(api_inbound["port"], json!(1081));
        for key in [
            "statsInboundUplink",
            "statsInboundDownlink",
            "statsOutboundUplink",
            "statsOutboundDownlink",
        ] {
            assert_eq!(
                config["policy"]["system"][key],
                json!(true),
                "{key} must be true"
            );
        }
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
            api_listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1081),
            selected,
            proxy_dns: BTreeMap::new(),
            log_level: LogLevel::Info,
            addresses: vec!["198.18.0.1/15".to_string()],
            gateway: "198.18.0.1".to_string(),
            mtu: 1500,
            dns_server_addr: "198.18.0.2".to_string(),
            physical_interface: "en0".to_string(),
        }
    }

    fn tun_config(input: &TunConfigInputs) -> Value {
        serde_json::from_str(&generate_tun(input).expect("generate TUN configuration"))
            .expect("valid JSON")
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
        assert_eq!(tun["settings"]["dns"], json!(["198.18.0.2"]));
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
        input.proxy_dns.insert(
            "a.example.com".into(),
            vec!["192.0.2.1".parse().unwrap(), "2001:db8::1".parse().unwrap()],
        );
        let config = tun_config(&input);
        assert_eq!(
            config["dns"]["hosts"],
            json!({"full:a.example.com": ["192.0.2.1", "2001:db8::1"]})
        );
        let mut expected = outbound_with_tag(&input.selected).unwrap();
        expected["streamSettings"]["sockopt"]["domainStrategy"] = json!("ForceIP");
        assert_eq!(config["outbounds"][0], expected);

        input.selected.outbound["streamSettings"]["sockopt"] = json!("invalid");
        assert!(generate_tun(&input).is_err());
    }

    /// Route TUN to the node and API to its own tag. Bind direct to the physical interface to avoid a loop.
    #[test]
    fn tun_routes_to_the_selected_node_and_binds_direct_to_the_physical_interface() {
        let node = spec("bm9kZS0x", "vless");
        let config = tun_config(&tun_inputs(node.clone()));
        let node_tag_value = node_tag(&node.node_id);
        assert!(config.get("dns").is_none());

        let outbounds = config["outbounds"].as_array().expect("outbounds");
        assert_eq!(outbounds.len(), 2);
        assert_eq!(outbounds[0]["tag"], json!(node_tag_value));
        assert_eq!(outbounds[0]["protocol"], json!("vless"));
        assert_eq!(outbounds[1]["tag"], json!(DIRECT_TAG));
        assert_eq!(outbounds[1]["protocol"], json!("freedom"));
        assert_eq!(
            outbounds[1]["streamSettings"]["sockopt"]["interface"],
            json!("en0"),
            "direct must bind to the physical interface to prevent a route loop"
        );

        let rules = config["routing"]["rules"].as_array().expect("rules");
        assert_eq!(rules.len(), 2);
        let tun_rule = rules
            .iter()
            .find(|r| r["inboundTag"] == json!([TUN_TAG]))
            .expect("TUN rule");
        assert_eq!(tun_rule["outboundTag"], json!(node_tag_value));
        let api_rule = rules
            .iter()
            .find(|r| r["inboundTag"] == json!([API_TAG]))
            .expect("API rule");
        assert_eq!(api_rule["outboundTag"], json!(API_TAG));

        assert_eq!(config["api"]["services"], json!(["StatsService"]));
        assert_eq!(config["stats"], json!({}));
        let api_inbound = config["inbounds"]
            .as_array()
            .expect("inbounds")
            .iter()
            .find(|i| i["tag"] == json!(API_TAG))
            .expect("API inbound");
        assert_eq!(api_inbound["protocol"], json!("dokodemo-door"));
        assert_eq!(api_inbound["port"], json!(1081));
    }

    #[test]
    fn tun_omits_dns_when_the_sentinel_is_empty() {
        let mut input = tun_inputs(spec("a", "vless"));
        input.dns_server_addr = "   ".to_string();
        let config = tun_config(&input);
        assert!(
            tun_inbound(&config)["settings"].get("dns").is_none(),
            "empty sentinel should omit the dns field"
        );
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
        input.dns_server_addr = "dns.local".into();
        assert_eq!(
            generate_tun(&input)
                .expect_err("DNS sentinel must be an IP")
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
