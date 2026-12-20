//! Parse Xray JSON subscriptions exported by self-hosted panels.
//!
//! Read Xray configuration JSON with a top-level outbounds list. These outbound objects already use Xray's
//! field names. Single proxies get a generated tag. Groups keep their local tags and selectors.
//!
//! Skip freedom, blackhole and dns infrastructure outbounds; they cannot be selected as servers. Reject
//! an unsupported profile as a unit so the picker never exposes individual balancer members.

use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

use tp_contract::error::{bad_request, ErrorBody};
use tp_contract::model::PeerTransport;

use crate::{endpoint_of, node_id, ParsedNode};

// Decode DNS before converting the rest of the profile to Value. A JSON map
// would silently replace repeated fields, including a resolver list with {}.
struct Profile {
    object: Value,
    dns: Option<crate::DnsPolicy>,
}

impl<'de> serde::Deserialize<'de> for Profile {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        use serde::de::{Error, MapAccess, Visitor};
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Profile;
            fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
                out.write_str("an Xray profile")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Profile, M::Error> {
                let mut fields = serde_json::Map::new();
                let mut dns = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key.eq_ignore_ascii_case("dns") {
                        if dns.is_some() {
                            return Err(M::Error::duplicate_field("dns"));
                        }
                        dns = Some(map.next_value::<&serde_json::value::RawValue>()?.get());
                    } else {
                        fields.insert(key, map.next_value()?);
                    }
                }
                let dns = match dns {
                    None | Some("null") => None,
                    Some(raw) if raw.strip_prefix('{').is_some_and(|s| s.trim_start() == "}") => {
                        None
                    }
                    Some(raw) if raw.starts_with('{') => {
                        Some(serde_json::from_str(raw).map_err(M::Error::custom)?)
                    }
                    _ => return Err(M::Error::custom("expected a DNS object")),
                };
                Ok(Profile {
                    object: Value::Object(fields),
                    dns,
                })
            }
        }
        decoder.deserialize_map(Fields)
    }
}

fn decode_profile(body: &str) -> Result<Profile, ErrorBody> {
    let profile: Profile = serde_json::from_str(body).map_err(|err| {
        bad_request(format!(
            "Invalid Xray profile or DNS settings at line {}, column {}",
            err.line(),
            err.column()
        ))
    })?;
    fields(&profile.object).map_err(bad_request)?;
    Ok(profile)
}

pub(crate) fn parse(body: &str) -> Result<(Vec<ParsedNode>, Option<String>), ErrorBody> {
    if body.trim_start().starts_with('[') {
        let profiles: Vec<&serde_json::value::RawValue> =
            serde_json::from_str(body).map_err(|err| {
                bad_request(format!(
                    "Invalid Xray JSON at line {}, column {}",
                    err.line(),
                    err.column()
                ))
            })?;
        return parse_array(&profiles);
    }
    let profile = decode_profile(body)?;
    if has_balancer(&profile.object) {
        let node = group(&profile.object, profile.dns)
            .ok_or_else(|| bad_request("Unsupported Xray balancer profile"))?;
        node.validate_dns()?;
        Ok((vec![node], None))
    } else {
        Ok((parse_object(&profile.object, profile.dns)?, None))
    }
}

fn parse_array(
    profiles: &[&serde_json::value::RawValue],
) -> Result<(Vec<ParsedNode>, Option<String>), ErrorBody> {
    // A later conflict invalidates the first occurrence too. Resolve IDs before emitting nodes
    // so reordering a subscription can never change which of two conflicting proxies is selected.
    let mut candidates: Vec<(usize, ParsedNode)> = Vec::new();
    let mut first_by_id = HashMap::new();
    let mut skipped = Vec::new();
    for (index, profile) in profiles.iter().enumerate() {
        let Some(node) = decode_profile(profile.get())
            .ok()
            .and_then(parse_profile)
            .filter(|node| node.validate_dns().is_ok())
        else {
            skipped.push(index + 1);
            continue;
        };
        let current = candidates.len();
        let first = first_by_id.entry(node.id.clone()).or_insert(Some(current));
        if first.is_some_and(|i| i != current && candidates[i].1 != node) {
            *first = None;
        }
        candidates.push((index + 1, node));
    }

    let mut nodes = Vec::new();
    for (index, (position, node)) in candidates.into_iter().enumerate() {
        match first_by_id[&node.id] {
            None => skipped.push(position),
            Some(first) if first == index => nodes.push(node),
            Some(_) => continue, // Exact duplicate.
        }
    }
    let warning = (!skipped.is_empty()).then(|| {
        let count = skipped.len();
        skipped.sort_unstable();
        skipped.truncate(20);
        format!("Skipped unsupported, invalid or ambiguous Xray profiles at positions {skipped:?} ({count} total)")
    });
    if nodes.is_empty() {
        return Err(bad_request(
            warning.unwrap_or_else(|| "Empty Xray profile array".into()),
        ));
    }
    Ok((nodes, warning))
}

fn has_balancer(profile: &Value) -> bool {
    profile
        .pointer("/routing/balancers")
        .is_some_and(|b| b.as_array().is_none_or(|a| !a.is_empty()))
        || profile
            .pointer("/routing/rules")
            .and_then(Value::as_array)
            .is_some_and(|rules| rules.iter().any(|rule| rule.get("balancerTag").is_some()))
}

// Only copy the supported sniffing policy. Provider listeners never enter the saved node.
fn sniffing(profile: &Value) -> Option<Value> {
    let socks = profile["inbounds"]
        .as_array()?
        .iter()
        .find(|i| i["protocol"] == "socks")?;
    let policy = socks.get("sniffing")?;
    // Don't inspect payloads when the profile restricts inspection to metadata or excludes hosts.
    let excluded = |key: &str| match &policy[key] {
        Value::Null => false,
        Value::Array(items) => !items.is_empty(),
        _ => true,
    };
    let keys = [
        "enabled",
        "destOverride",
        "routeOnly",
        "metadataOnly",
        "domainsExcluded",
        "ipsExcluded",
    ];
    if !canonical_keys(policy, &keys)
        || policy["enabled"] != true
        || policy["metadataOnly"] == true
        || excluded("domainsExcluded")
        || excluded("ipsExcluded")
    {
        return Some(json!({"enabled": false}));
    }
    let requested = |name| match &policy["destOverride"] {
        Value::String(list) => list.split(',').any(|s| s.eq_ignore_ascii_case(name)),
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .any(|s| s.eq_ignore_ascii_case(name)),
        _ => false,
    };
    let mut protocols = vec![];
    if requested("http") {
        protocols.push("http");
    }
    if requested("tls") || requested("https") || requested("ssl") {
        protocols.push("tls");
    }
    Some(json!({
        "enabled": true, "destOverride": protocols, "routeOnly": policy["routeOnly"] == true
    }))
}

fn parse_profile(input: Profile) -> Option<ParsedNode> {
    let profile = &input.object;
    if has_balancer(profile) {
        return group(profile, input.dns);
    }
    let remarks = display_name(profile.get("remarks"));
    let mut proxy = None;
    for outbound in profile.get("outbounds")?.as_array()? {
        let name = remarks.or_else(|| {
            display_name(outbound.get("tag")).filter(|s| !s.eq_ignore_ascii_case("proxy"))
        });
        if let Some(mut node) = convert(outbound, name.unwrap_or_default()).ok()? {
            if proxy.is_some() || !valid_label(&node.endpoint) {
                return None;
            }
            node.sniffing = sniffing(profile);
            proxy = Some(node);
        }
    }
    let mut node = proxy?;
    node.dns = input.dns;
    Some(node)
}

fn prefixes(value: &Value) -> Option<Vec<&str>> {
    let selectors: Vec<_> = value
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()?;
    // Xray matches prefixes against every outbound in the process, including the local API.
    if selectors.is_empty()
        || selectors
            .iter()
            .any(|s| "api".starts_with(s) || "direct".starts_with(s))
    {
        return None;
    }
    Some(selectors)
}

// Xray's Go decoder also folds long S and the Kelvin sign onto ASCII keys.
// Reject these aliases in config objects we inspect, leaving header names and values alone.
fn fields(value: &Value) -> Result<&serde_json::Map<String, Value>, &'static str> {
    let fields = value
        .as_object()
        .ok_or("expected an Xray settings object")?;
    if fields.keys().any(|key| key.contains(['ſ', 'K'])) {
        return Err("ambiguous Xray settings key");
    }
    Ok(fields)
}

// Follow Xray's case-insensitive lookup, but never guess between duplicate spellings.
pub(super) fn field<'a>(object: &'a Value, name: &str) -> Result<&'a Value, &'static str> {
    if object.is_null() {
        return Ok(&Value::Null);
    }
    let mut matching = fields(object)?
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name));
    match (matching.next(), matching.next()) {
        (None, _) => Ok(&Value::Null),
        (Some((_, value)), None) => Ok(value),
        _ => Err("duplicate Xray settings"),
    }
}

// Xray matches JSON keys without regard to case. Do not let a second spelling override
// a validated selector, fallback, protocol or probe destination.
fn canonical_keys(value: &Value, names: &[&str]) -> bool {
    fields(value).is_ok_and(|fields| {
        fields.keys().all(|key| {
            names
                .iter()
                .all(|name| key == name || !key.eq_ignore_ascii_case(name))
        })
    })
}

fn group(profile: &Value, dns: Option<crate::DnsPolicy>) -> Option<ParsedNode> {
    let routing = &profile["routing"];
    let [balancer] = routing["balancers"].as_array()?.as_slice() else {
        return None;
    };
    let tag = balancer["tag"].as_str().filter(|s| valid_label(s))?;
    let rules = routing["rules"].as_array()?;
    let (last, earlier) = rules.split_last()?;
    if !canonical_keys(balancer, &["tag", "selector", "strategy", "fallbackTag"])
        || balancer
            .get("strategy")
            .is_some_and(|s| !canonical_keys(s, &["type", "settings"]))
        || last["balancerTag"] != tag
        || !matches!(last["network"].as_str(), Some("tcp,udp" | "udp,tcp"))
        || !last
            .as_object()?
            .keys()
            .all(|k| matches!(k.as_str(), "type" | "network" | "balancerTag" | "ruleTag"))
        || earlier.iter().any(|r| r.get("balancerTag").is_some())
    {
        return None;
    }
    let selectors = prefixes(&balancer["selector"])?;
    let fallback = balancer
        .get("fallbackTag")
        .map_or(Some(""), Value::as_str)?;
    let strategy = balancer
        .pointer("/strategy/type")
        .map_or(Some("random"), Value::as_str)?;
    let needs_health = match strategy.to_ascii_lowercase().as_str() {
        "leastload" | "leastping" => true,
        "roundrobin" | "random" => !fallback.is_empty(),
        _ => return None,
    };

    let mut members = Vec::new();
    let mut tags = HashSet::new();
    let mut endpoints = Vec::new();
    let mut selected = false;
    for outbound in profile["outbounds"].as_array()? {
        let name = outbound["tag"].as_str().unwrap_or_default();
        if !name.is_empty() && !tags.insert(name) {
            return None;
        }
        let matches = selectors.iter().any(|s| name.starts_with(s));
        let protocol = outbound["protocol"].as_str()?.to_ascii_lowercase();
        if infrastructure(&protocol) {
            if matches || (!fallback.is_empty() && name == fallback) {
                return None;
            }
            continue;
        }
        let stream = field(outbound, "streamSettings").ok()?;
        if !valid_label(name)
            || matches!(name, "api" | "direct")
            || earlier.iter().any(|rule| rule["outboundTag"] == name)
        {
            return None;
        }
        for key in ["tlsSettings", "realitySettings"] {
            if text_field(field(stream, key).ok()?, "masterKeyLog") != Ok("") {
                return None;
            }
        }
        let (host, port) = dial_endpoint(outbound, &protocol, stream).ok()?;
        let endpoint = endpoint_of(host, port);
        if !valid_label(&endpoint) {
            return None;
        }
        // Xray defaults to its first outbound when no fallback is configured.
        if matches || name == fallback || (fallback.is_empty() && members.is_empty()) {
            selected |= matches;
            endpoints.push(endpoint);
            members.push(outbound);
        }
    }
    if !selected || members.len() > 64 || (!fallback.is_empty() && !tags.contains(fallback)) {
        return None;
    }

    // Store a portable Xray fragment. Listeners, API, DNS and ordinary routing remain local.
    let mut outbound =
        json!({"outbounds": members, "routing": {"balancers": [balancer], "rules": [last]}});
    add_observer(profile, &members, needs_health, &mut outbound)?;
    let name = display_name(profile.get("remarks")).unwrap_or(tag);
    endpoints.sort_unstable();
    Some(ParsedNode {
        id: node_id("balancer", &endpoints.join(","), 0, name),
        name: name.to_owned(),
        protocol: "balancer".into(),
        endpoint: if members.len() == 1 {
            "1 server".into()
        } else {
            format!("{} servers", members.len())
        },
        outbound,
        sniffing: sniffing(profile),
        dns,
        original_link: None,
    })
}

fn add_observer(
    profile: &Value,
    members: &[&Value],
    needs_health: bool,
    outbound: &mut Value,
) -> Option<()> {
    let observer = match (profile.get("burstObservatory"), profile.get("observatory")) {
        (Some(burst), None) => {
            let ping = &burst["pingConfig"];
            if !canonical_keys(burst, &["pingConfig", "subjectSelector"])
                || !canonical_keys(
                    ping,
                    &["sampling", "httpMethod", "destination", "connectivity"],
                )
                || ping
                    .get("sampling")
                    .is_some_and(|n| n.as_u64().is_none_or(|n| n > 64))
                || ping
                    .get("httpMethod")
                    .is_some_and(|m| m != "HEAD" && m != "GET")
            {
                return None;
            }
            Some(("burstObservatory", burst))
        }
        (None, Some(observer)) if canonical_keys(observer, &["subjectSelector", "probeURL"]) => {
            Some(("observatory", observer))
        }
        (None, None) if !needs_health => None,
        _ => return None,
    };
    if let Some((key, observer)) = observer {
        let subjects = prefixes(&observer["subjectSelector"])?;
        if !members
            .iter()
            .filter_map(|m| m["tag"].as_str())
            .any(|tag| subjects.iter().any(|s| tag.starts_with(s)))
        {
            return None;
        }
        outbound[key] = observer.clone();
    }
    Some(())
}

// A member must have one independent dial destination. Xray accepts alternate key
// casing and gives a flat settings.address precedence over vnext/servers.
fn dial_endpoint<'a>(
    member: &'a Value,
    protocol: &str,
    stream: &Value,
) -> Result<(&'a str, u16), &'static str> {
    let settings = &member["settings"];
    let [server] = servers(member, protocol).map_err(|_| "Invalid proxy server settings")? else {
        return Err("Endpoint pinning requires one server per proxy");
    };
    if !canonical_keys(member, &["tag", "protocol", "settings"])
        || !canonical_keys(settings, &["address", "port", "vnext", "servers"])
        || !canonical_keys(server, &["address", "port"])
        || (protocol != "hysteria" && !settings["address"].is_null())
    {
        return Err("Conflicting proxy address settings");
    }
    if !field(member, "proxySettings")?.is_null()
        || !text_field(field(stream, "sockopt")?, "dialerProxy")?.is_empty()
    {
        return Err("Endpoint pinning does not support chained proxies");
    }
    let network = transport(stream)?;
    if network.eq_ignore_ascii_case("xhttp") || network.eq_ignore_ascii_case("splithttp") {
        for key in ["xhttpSettings", "splithttpSettings"] {
            let options = field(stream, key)?;
            for source in [options, field(options, "extra")?] {
                if !field(source, "downloadSettings")?.is_null() {
                    return Err(
                        "Endpoint pinning does not support a separate XHTTP download connection",
                    );
                }
            }
        }
    }
    server_address(server).map_err(|_| "Invalid proxy address or port")
}

// Xray's method takes precedence over network when both are set.
fn transport(stream: &Value) -> Result<&str, &'static str> {
    match field(stream, "method")? {
        Value::Null => text_field(stream, "network"),
        method => method.as_str().ok_or("Invalid Xray transport method"),
    }
}

fn text_field<'a>(object: &'a Value, name: &str) -> Result<&'a str, &'static str> {
    match field(object, name)? {
        Value::Null => Ok(""),
        value => value.as_str().ok_or("Expected an Xray text setting"),
    }
}

/// Check a stored proxy or group without consulting the network. Startup repeats
/// this check because the subscription can change while a switch is in progress.
pub fn tunnel_hosts(outbound: &Value) -> Result<BTreeSet<String>, ErrorBody> {
    Ok(tunnel_endpoints(outbound)?
        .into_iter()
        .map(|(host, ..)| host)
        .collect())
}

fn proxy_members(outbound: &Value) -> Result<&[Value], ErrorBody> {
    if outbound.get("protocol").is_some() {
        Ok(std::slice::from_ref(outbound))
    } else {
        outbound["outbounds"]
            .as_array()
            .filter(|members| !members.is_empty())
            .map(Vec::as_slice)
            .ok_or_else(|| bad_request("Missing balancer members"))
    }
}

impl ParsedNode {
    /// Check imports before saving and recheck saved records before connecting or switching.
    pub fn validate_dns(&self) -> Result<(), ErrorBody> {
        let Some(policy) = &self.dns else {
            return Ok(());
        };
        policy.validate_endpoints()?;
        let needs_hostname = policy.needs_hostname();
        for member in proxy_members(&self.outbound)? {
            // Profile DNS needs a pinnable proxy endpoint in both modes.
            member_endpoint(member).map_err(bad_request)?;
            let strategy = text_field(member, "targetStrategy").map_err(bad_request)?;
            if strategy.is_empty() || strategy.eq_ignore_ascii_case("AsIs") {
                continue;
            }
            // Resolving a resolver through itself would prevent bootstrap.
            if needs_hostname {
                return Err(bad_request(
                    "DoH hostnames require targetStrategy AsIs on every proxy",
                ));
            }
            // Xray's UseIP variants send the original hostname to the portal
            // when DNS fails. Only ForceIP variants stop on lookup failure.
            if !matches!(
                strategy.to_ascii_lowercase().as_str(),
                "forceip" | "forceipv4" | "forceipv6" | "forceipv4v6" | "forceipv6v4"
            ) {
                return Err(bad_request(
                    "Profile DNS requires targetStrategy AsIs or a ForceIP strategy on every proxy",
                ));
            }
        }
        Ok(())
    }
}

/// Return each member's dial target in profile order, including shared hosts.
pub fn tunnel_endpoints(outbound: &Value) -> Result<Vec<(String, u16, PeerTransport)>, ErrorBody> {
    proxy_members(outbound)?
        .iter()
        .map(member_endpoint)
        .collect::<Result<_, _>>()
        .map_err(bad_request)
}

/// Return the unique host that a tunnel can pin before switching DNS.
pub fn member_host(member: &Value) -> Result<String, &'static str> {
    member_endpoint(member).map(|(host, ..)| host)
}

/// Identify the dial endpoint for tunnel and profile DNS bootstrap.
fn member_endpoint(member: &Value) -> Result<(String, u16, PeerTransport), &'static str> {
    let protocol = member["protocol"]
        .as_str()
        .ok_or("Missing proxy protocol")?
        .to_ascii_lowercase();
    let stream = field(member, "streamSettings")?;
    let (host, port) = dial_endpoint(member, &protocol, stream)?;
    // Xray strips only one matching pair. Never pin a different spelling.
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if host.is_empty() || host.contains(['[', ']']) || host.trim() != host {
        return Err("Invalid proxy hostname or IP address");
    }

    // XDrive dials storage service endpoints instead of the advertised server.
    let network = transport(stream)?.to_ascii_lowercase();
    if network == "xdrive" {
        return Err("Cannot pin XDrive storage endpoints");
    }
    // These UDP masks contact their own resolvers or coordination servers.
    if let Some(masks) = field(field(stream, "finalmask")?, "udp")?.as_array() {
        for mask in masks {
            let kind = text_field(mask, "type")?;
            if kind.eq_ignore_ascii_case("xdns") || kind.eq_ignore_ascii_case("realm") {
                return Err("Cannot pin the extra servers used by XDNS or Realm");
            }
        }
    }
    let strategy = text_field(field(stream, "sockopt")?, "addressPortStrategy")?;
    if !strategy.is_empty()
        && !strategy.eq_ignore_ascii_case("none")
        && host.parse::<std::net::IpAddr>().is_err()
    {
        return Err("Endpoint pinning does not support TXT or SRV overrides for a proxy hostname");
    }
    if text_field(stream, "security")?.eq_ignore_ascii_case("tls")
        && text_field(field(stream, "tlsSettings")?, "echConfigList")?.contains("://")
    {
        return Err("Endpoint pinning requires static ECH settings");
    }
    // Fold case only for lookup. Keep the final dot for the system resolver
    // and leave the original outbound spelling intact for TLS.
    let transport = match (protocol.as_str(), network.as_str()) {
        ("hysteria", _) | (_, "hysteria" | "quic" | "kcp" | "mkcp") => PeerTransport::Udp,
        ("ss" | "shadowsocks" | "socks", _) | (_, "xhttp" | "splithttp") => PeerTransport::Both,
        _ => PeerTransport::Tcp,
    };
    Ok((host.to_ascii_lowercase(), port, transport))
}

fn display_name(value: Option<&Value>) -> Option<&str> {
    value?.as_str().map(str::trim).filter(|s| valid_label(s))
}

fn valid_label(text: &str) -> bool {
    !text.is_empty() && text.len() <= 512 && !text.chars().any(char::is_control)
}

fn parse_object(
    document: &Value,
    dns: Option<crate::DnsPolicy>,
) -> Result<Vec<ParsedNode>, ErrorBody> {
    let outbounds = document
        .get("outbounds")
        .and_then(Value::as_array)
        .ok_or_else(|| bad_request("Xray JSON subscription has no outbounds array"))?;
    if outbounds.is_empty() {
        return Err(bad_request(
            "Xray JSON subscription has an empty outbounds array",
        ));
    }

    let sniffing = sniffing(document);
    let url_bytes = dns.as_ref().map_or(0, crate::DnsPolicy::url_bytes);
    let mut nodes = Vec::new();
    for (index, outbound) in outbounds.iter().enumerate() {
        let name = outbound
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if let Some(mut node) = convert(outbound, name).map_err(|reason| {
            // Authentication may be nested anywhere in the outbound, including streamSettings.
            bad_request(format!("Failed to parse entry {}: {reason}", index + 1))
                .with_detail(serde_json::json!({"index": index + 1, "reason": reason}))
        })? {
            // One profile may expand into thousands of saved nodes. Bound the
            // combined size of their copied resolver URLs to one subscription.
            if url_bytes * (nodes.len() + 1) > crate::MAX_BODY_BYTES {
                return Err(bad_request(
                    "Combined DoH URLs exceed the subscription size limit",
                ));
            }
            node.sniffing = sniffing.clone();
            node.dns = dns.clone();
            node.validate_dns()?;
            nodes.push(node);
        }
    }

    if nodes.is_empty() {
        return Err(bad_request(
            "Xray JSON subscription contains no node outbounds (only freedom/blackhole/dns)",
        ));
    }
    Ok(nodes)
}

fn infrastructure(protocol: &str) -> bool {
    matches!(protocol, "freedom" | "blackhole" | "dns")
}

fn convert(outbound: &Value, name: &str) -> Result<Option<ParsedNode>, String> {
    let protocol = outbound
        .get("protocol")
        .and_then(Value::as_str)
        .ok_or("outbound is missing protocol")?
        .to_ascii_lowercase();
    if infrastructure(&protocol) {
        return Ok(None);
    }
    let first = servers(outbound, &protocol)?
        .first()
        .ok_or("empty server list")?;
    let (address, port) = server_address(first)?;
    let name = if name.trim().is_empty() {
        format!("{address}:{port}")
    } else {
        name.to_owned()
    };

    // Keep the outbound object, including mux and proxySettings. Remove only tag.
    let mut content = outbound.clone();
    if let Some(object) = content.as_object_mut() {
        object.remove("tag");
    }

    Ok(Some(ParsedNode {
        id: node_id(&protocol, address, port, &name),
        name,
        protocol,
        endpoint: endpoint_of(address, port),
        outbound: content,
        sniffing: None,
        dns: None,
        original_link: None,
    }))
}

/// Import can display the first server. Tunnel setup needs one unambiguous dial address.
fn servers<'a>(outbound: &'a Value, protocol: &str) -> Result<&'a [Value], String> {
    let settings = outbound
        .get("settings")
        .ok_or("outbound is missing settings")?;
    let list = match protocol {
        "hysteria" => {
            crate::hysteria::validate(outbound)?;
            return Ok(std::slice::from_ref(settings));
        }
        "vmess" | "vless" => "vnext",
        "trojan" | "shadowsocks" | "ss" | "socks" | "http" => "servers",
        _ => return Err("unsupported Xray outbound protocol".into()),
    };
    settings[list]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("no server in settings.{list}"))
}

fn server_address(server: &Value) -> Result<(&str, u16), String> {
    let address = server
        .get("address")
        .and_then(Value::as_str)
        .ok_or("server is missing address")?;
    let port = server
        .get("port")
        .and_then(Value::as_u64)
        .ok_or("server is missing port")?;
    let port = u16::try_from(port).map_err(|_| format!("port out of range: {port}"))?;
    if port == 0 || address.trim().is_empty() {
        return Err("invalid server address or port".to_string());
    }
    Ok((address, port))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_dial_settings_can_override_the_tunnel_endpoint() {
        let mut proxy = json!({"protocol":"trojan","settings":{"servers":[
            {"address":"portal.test","port":443,"password":"test"}]}});
        proxy["streamSettings"] = json!({"network":"ws","wsSettings":{"headers":{
            "dialerProxy":"header","downloadSettings":"header","proxySettings":"header"
        }}});
        assert_eq!(member_host(&proxy), Ok("portal.test".into()));
        for stream in [
            json!({"sockopt":"invalid"}),
            json!({"ſockopt":{"dialerProxy":"direct"}}),
            json!({"sockopt":{"domainſtrategy":"AsIs"}}),
            json!({"socKopt":{"dialerProxy":"direct"}}),
            json!({"network":"xhttp","xhttpSettings":{"downloadSettings":{}}}),
            json!({"sockopt":{},"SockOpt":"invalid"}),
            json!({"sockopt":{},"SockOpt":{"DialerProxy":"direct"}}),
            json!({"network":"SplitHTTP","splitHTTPSettings":{"DownloadSettings":{"address":"down.test"}}}),
            json!({"network":"tcp","Method":"XHTTP","xhttpSettings":{"Extra":{"downloadSettings":{}}}}),
        ] {
            proxy["streamSettings"] = stream;
            assert!(member_host(&proxy).is_err());
        }
    }

    #[test]
    fn inactive_xhttp_downloads_do_not_change_the_dial_endpoint() {
        let mut proxy = json!({"protocol":"socks","settings":{"servers":[
            {"address":"portal.test","port":443}]}});
        for stream in [
            json!({"xhttpSettings":{"downloadSettings":{}}}),
            json!({"network":"tcp","splitHTTPSettings":{"extra":{"downloadSettings":{}}}}),
            json!({"network":"xhttp","method":"tcp","xhttpSettings":{"downloadSettings":{}}}),
        ] {
            proxy["streamSettings"] = stream;
            assert!(tunnel_hosts(&proxy).is_ok());
        }
    }

    #[test]
    fn tunnel_lookups_fold_case_but_keep_absolute_names_distinct() {
        let member = |host: &str| {
            json!({"protocol":"socks",
            "settings":{"servers":[{"address":host,"port":443}]}})
        };
        let group = json!({"outbounds":[member("Portal.test"),member("portal.test"),
            member("PORTAL.test."),member("portal.test.")]});
        assert_eq!(
            tunnel_hosts(&group).unwrap(),
            BTreeSet::from(["portal.test".into(), "portal.test.".into()])
        );
    }

    #[test]
    fn tunnel_pins_the_host_xray_dials() {
        let mut proxy = json!({"protocol":"trojan","settings":{"servers":[
            {"address":"[2001:db8::1]","port":443,"password":"test"}]}});
        assert_eq!(member_host(&proxy), Ok("2001:db8::1".into()));
        for host in [
            "[[portal.test]]",
            "[portal.test",
            "portal.test]",
            "[]",
            " portal.test",
        ] {
            proxy["settings"]["servers"][0]["address"] = json!(host);
            assert!(tunnel_hosts(&proxy)
                .unwrap_err()
                .message
                .contains("hostname"));
        }
        proxy["settings"]["servers"][0]["address"] = json!("portal.test");
        for stream in [
            json!({"network":"xdrive"}),
            json!({"network":"tcp","Method":"XDrive"}),
        ] {
            proxy["streamSettings"] = stream;
            assert!(tunnel_hosts(&proxy).unwrap_err().message.contains("XDrive"));
        }
    }

    #[test]
    fn udp_masks_must_use_the_pinned_endpoint() {
        let mut proxy = json!({"protocol":"hysteria","settings":{"version":2,"address":"192.0.2.1","port":443},
            "streamSettings":{"network":"hysteria","security":"tls","hysteriaSettings":{"version":2,"auth":"test"},
                "finalmask":{"udp":[{"type":"salamander","settings":{"password":"test"}}]}}});
        assert_eq!(member_host(&proxy), Ok("192.0.2.1".into()));
        for kind in ["xdns", "realm"] {
            proxy["streamSettings"]["finalmask"]["udp"][0] = json!({"Type":kind});
            assert!(member_host(&proxy).unwrap_err().contains("extra servers"));
        }
    }

    #[test]
    fn tunnel_bootstrap_never_needs_another_dns_query() {
        let proxy = json!({"protocol":"trojan","settings":{"servers":[
            {"address":"portal.test","port":443,"password":"test"}]},
            "streamsettings":{"Security":"TLS","SockOpt":{"addressPortStrategy":"NoNe","dialerProxy":""},
                "TLSSettings":{"echConfigList":"AAEC"}}});
        assert_eq!(member_host(&proxy), Ok("portal.test".into()));
        for strategy in ["TxtAddressOnly", "srvPortOnly", "txtPortAndAddress"] {
            let mut other = proxy.clone();
            other["streamsettings"]["SockOpt"] = json!({"ADDRESSPORTSTRATEGY":strategy});
            assert!(tunnel_hosts(&other).unwrap_err().message.contains("TXT"));
            other["settings"]["servers"][0]["address"] = json!("192.0.2.1");
            assert_eq!(member_host(&other), Ok("192.0.2.1".into()));
        }
        for options in [
            json!({"addressPortStrategy":[]}),
            json!({"addressPortStrategy":"none","AddressPortStrategy":"srvPortOnly"}),
        ] {
            let mut other = proxy.clone();
            other["settings"]["servers"][0]["address"] = json!("192.0.2.1");
            other["streamsettings"]["SockOpt"] = options;
            assert!(member_host(&other).is_err());
        }
        let mut other = proxy.clone();
        other["streamsettings"]["TLSSettings"] =
            json!({"ECHConfigList":"portal.test+https://dns.test/dns-query"});
        assert!(tunnel_hosts(&other).unwrap_err().message.contains("ECH"));
        for security in ["none", "reality", ""] {
            other["streamsettings"]["Security"] = json!(security);
            assert_eq!(member_host(&other), Ok("portal.test".into()));
        }
        let mut other = proxy.clone();
        other["streamSettings"] = json!({});
        assert!(member_host(&other).is_err());
        let mut other = proxy.clone();
        other["proxySettings"] = json!("");
        assert!(member_host(&other).is_err());
        let mut other = proxy;
        other["settings"]["servers"][0]["addreſs"] = json!("other.test");
        assert!(member_host(&other).is_err());
    }

    #[test]
    fn dns_stays_private_and_distinguishes_otherwise_identical_profiles() {
        let proxy = json!({"protocol":"trojan","settings":{"servers":[{"address":"portal.test","port":443}]}});
        let mut profile = json!({"outbounds":[proxy],"dns":{
            "servers":["https://one.test/a",{"address":"https://[2001:db8::1]:8443/b"}],
            "queryStrategy":"UseIP"
        }});
        let node = crate::parse(profile.to_string()).unwrap().nodes.remove(0);
        let saved = serde_json::to_value(&node).unwrap();
        assert_eq!(
            saved["dns"],
            json!({"servers":["https://one.test/a","https://[2001:db8::1]:8443/b"],"queryStrategy":"UseIP"})
        );
        assert_eq!(serde_json::from_value::<ParsedNode>(saved).unwrap(), node);
        let other = profile.clone();
        profile["dns"]["servers"] = json!(["https://three.test/c"]);
        assert!(crate::parse(json!([profile, other]).to_string()).is_err());
        profile.as_object_mut().unwrap().remove("dns");
        let plain = crate::parse(profile.to_string()).unwrap().nodes.remove(0);
        assert!(plain.dns.is_none());
        assert_eq!(plain.id, node.id);
        let legacy = serde_json::to_value(&plain).unwrap();
        assert!(legacy.get("dns").is_none());
        assert_eq!(serde_json::from_value::<ParsedNode>(legacy).unwrap(), plain);
    }

    #[test]
    fn doh_hostnames_must_be_valid_tls_names_at_import_and_on_reload() {
        let profile = |len| {
            json!({"outbounds":[{"protocol":"trojan","settings":{"servers":[{"address":"portal.test","port":443}]}}],
            "dns":{"servers":[format!("https://{}.test/dns-query","a".repeat(len))]}})
        };
        let mut node = crate::parse(profile(63).to_string())
            .unwrap()
            .nodes
            .remove(0);
        node.validate_dns().unwrap();
        let invalid = profile(64);
        assert!(crate::parse(invalid.to_string()).is_err());
        node.dns = serde_json::from_value(invalid["dns"].clone()).unwrap();
        assert!(node.validate_dns().is_err());
    }

    #[test]
    fn limits_doh_urls_before_copying_them_to_each_outbound() {
        let proxy = json!({"protocol":"trojan","settings":{"servers":[{"address":"portal.test","port":443}]}});
        let mut profile = json!({"outbounds":[proxy],"dns":{"servers":[format!("https://one.test/private/{}", "a".repeat(8192))]}});
        let error = crate::parse(profile.to_string()).unwrap_err();
        assert!(error.message.contains("8192"));
        assert!(!format!("{error:?}").contains("private"));
        let policy: crate::DnsPolicy = serde_json::from_value(profile["dns"].clone()).unwrap();
        assert!(policy.validate_endpoints().is_err());

        profile["dns"]["servers"][0] =
            json!(format!("https://one.test/private/{}", "a".repeat(8000)));
        profile["outbounds"] = json!(vec![proxy; 660]);
        let error = crate::parse(profile.to_string()).unwrap_err();
        assert!(error.message.contains("Combined"));
        assert!(!format!("{error:?}").contains("private"));
    }

    #[test]
    fn incompatible_dns_is_rejected_before_saving_or_skipped_in_a_mixed_array() {
        let valid = json!({"remarks":"valid", "dns":{"servers":["https://192.0.2.53/dns-query"]},
            "outbounds":[{"protocol":"trojan","targetStrategy":"ForceIP",
                "settings":{"servers":[{"address":"portal.test","port":443}]}}]});
        let mut recursive = valid.clone();
        recursive["dns"]["servers"][0] = json!("https://one.test/dns-query");
        let mut fallback = valid.clone();
        fallback["outbounds"][0]["targetStrategy"] = json!("UseIP");
        for invalid in [&recursive, &fallback] {
            let error = crate::parse(invalid.to_string()).unwrap_err();
            assert!(error.message.contains("targetStrategy"));
            assert!(crate::parse(json!([invalid]).to_string()).is_err());
        }
        let mixed = crate::parse(json!([recursive, valid, fallback]).to_string()).unwrap();
        assert_eq!(mixed.nodes.len(), 1);
        assert!(mixed.warning.unwrap().contains("[1, 3]"));
    }

    #[test]
    fn only_profile_dns_requires_pinnable_endpoints_at_import() {
        let mut profile = json!({"outbounds":[{"protocol":"http","settings":{"servers":[
            {"address":"127.0.0.1","port":8080}, {"address":"127.0.0.1","port":8081}
        ]}}]});
        let mut saved = crate::parse(profile.to_string()).unwrap().nodes.remove(0);
        assert!(saved.validate_dns().is_ok());
        profile["dns"] = json!({"servers":["https://one.test/dns-query"]});
        saved.dns = serde_json::from_value(profile["dns"].clone()).unwrap();
        let error = crate::parse(profile.to_string()).unwrap_err();
        assert!(error.message.contains("one server per proxy"));
        assert_eq!(saved.validate_dns().unwrap_err(), error);
        let mut valid = profile.clone();
        valid["outbounds"][0]["settings"]["servers"] = json!([{"address":"127.0.0.1","port":8080}]);
        let mixed = crate::parse(json!([valid, profile]).to_string()).unwrap();
        assert_eq!(mixed.nodes.len(), 1);
        assert!(mixed.warning.unwrap().contains("[2]"));
    }

    #[test]
    fn hostname_doh_requires_remote_resolution_on_every_member() {
        let proxy = json!({"protocol":"trojan","settings":{"servers":[{"address":"portal.test","port":443}]}});
        let mut node = crate::parse(
            json!({"outbounds":[proxy], "dns":{"servers":[
                "https://192.0.2.1/dns-query","https://two.test/dns-query"
            ]}})
            .to_string(),
        )
        .unwrap()
        .nodes
        .remove(0);
        node.outbound["TargetStrategy"] = json!("ForceIP");
        assert!(node.validate_dns().is_err());
        node.outbound = json!({"outbounds":[proxy, node.outbound]});
        assert!(node.validate_dns().is_err());
        let target = &mut node.outbound["outbounds"][1];
        target["TargetStrategy"] = json!("AsIs");
        assert!(node.validate_dns().is_ok());
        node.outbound["outbounds"][1]["targetStrategy"] = json!("UseIP");
        assert!(node.validate_dns().is_err());
        node.outbound["outbounds"][1]
            .as_object_mut()
            .unwrap()
            .remove("TargetStrategy");
        assert!(node.validate_dns().is_err());
        node.dns = Some(
            serde_json::from_value(json!({"servers":["https://[2001:db8::1]/dns-query"]})).unwrap(),
        );
        for strategy in ["UseIP", "useipv4", "UseIPv6", "UseIPv4v6", "UseIPv6v4"] {
            node.outbound["outbounds"][1]["targetStrategy"] = json!(strategy);
            assert!(node.validate_dns().is_err());
        }
        for strategy in [
            "AsIs",
            "ForceIP",
            "ForceIPv4",
            "ForceIPv6",
            "ForceIPv4v6",
            "ForceIPv6v4",
        ] {
            node.outbound["outbounds"][1]["targetStrategy"] = json!(strategy);
            assert!(node.validate_dns().is_ok());
        }
        node.outbound["outbounds"][1]["targetStrategy"] = json!("UseIP");
        node.dns = None;
        assert!(node.validate_dns().is_ok());
    }

    #[test]
    fn duplicate_dns_keys_are_rejected_before_json_can_replace_them() {
        let proxy = r#""outbounds":[{"protocol":"trojan","settings":{"servers":[{"address":"portal.test","port":443}]}}]"#;
        for fields in [
            r#""dns":{"servers":["https://private.test"]},"dns":{}"#,
            r#""dns":null,"DNS":{"servers":["https://private.test"]}"#,
            r#""dns":{"servers":[],"servers":["https://private.test"]}"#,
            r#""dns":{"servers":[{"address":"https://private.test","address":"https://other.test"}]}"#,
            r#""dns":[]"#,
        ] {
            let bad = format!("{{{proxy},{fields}}}");
            let error = crate::parse(&bad).unwrap_err();
            assert!(!format!("{error:?}").contains("private"));
            let parsed = crate::parse(format!("[{bad},{{{proxy}}}]")).unwrap();
            assert_eq!(parsed.nodes.len(), 1);
            assert!(parsed.warning.unwrap().contains("[1]"));
        }
    }

    #[test]
    fn unsupported_dns_never_silently_uses_the_default_or_reports_urls() {
        let proxy = json!({"protocol":"trojan","settings":{"servers":[{"address":"portal.test","port":443}]}});
        for dns in [
            json!({"servers":["http://secret.test/"]}),
            json!({"servers":["https+local://secret.test/"]}),
            json!({"servers":["https://secret@resolver.test/"]}),
            json!({"servers":["https://secret.test/","localhost"]}),
            json!({"servers":[{"address":"https://secret.test/","domains":["test"]}]}),
            json!({"servers":["https://secret.test/"],"queryStrategy":"UseIPv6"}),
            json!({"servers":["https://secret.test/"],"queryStrategy":{"UseIP":null}}),
            json!({"servers":["https://secret.test/"],"hosts":{"secret.test":"127.0.0.1"}}),
            json!({"servers":[]}),
        ] {
            let profile = json!({"outbounds":[proxy],"dns":dns});
            for document in [profile.clone(), json!([profile])] {
                let error = crate::parse(document.to_string()).unwrap_err();
                assert!(!format!("{error:?}").contains("secret"));
            }
        }
    }

    #[test]
    fn arrays_keep_single_proxies_and_report_skipped_positions() {
        let proxy = json!({
            "protocol": "shadowsocks", "tag": "proxy", "mux": {"enabled": true},
            "settings": {"servers": [{"address": "test.example", "port": 443, "password": "secret", "method": "aes-256-gcm"}]}
        });
        let direct = json!({"protocol": "freedom"});
        let body = json!([
            {"remarks": "  First ", "outbounds": [direct, proxy, {"protocol":"blackhole"}]},
            {"remarks":"secret", "outbounds":[{"protocol":"hysteria"}]},
            {"outbounds":[proxy, proxy]},
            {"routing":{"balancers":[{}]}, "outbounds":[proxy]},
            {"outbounds":[direct]},
            null,
            {"outbounds":[proxy]},
            {"outbounds":[{"protocol":"vless", "settings":{"vnext":[{"address":"test.example","port":4294967739_u64}]}}]},
            {"outbounds":[{"protocol":"http","tag":"Local","settings":{"servers":[{"address":"localhost","port":8080}]}}]}
        ]);
        let parsed = crate::parse(format!("\u{feff}  {body}")).unwrap();
        assert_eq!(parsed.format, crate::SubscriptionFormat::XrayJson);
        let names: Vec<_> = parsed.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["First", "test.example:443", "Local"]);
        assert_eq!(parsed.nodes[0].outbound["mux"], proxy["mux"]);
        assert_eq!(parsed.nodes[0].outbound["settings"], proxy["settings"]);
        assert!(parsed.nodes[0].outbound.get("tag").is_none());
        let warning = parsed.warning.unwrap();
        assert!(warning.contains("[2, 3, 4, 5, 6, 8]"));
        assert!(!warning.contains("secret"));
    }

    #[test]
    fn ambiguous_profiles_never_select_a_different_outbound_on_reorder() {
        let profile = |port, password| {
            json!({"outbounds": [{
                "protocol": "trojan", "tag":"proxy",
                "settings": {"servers": [{"address":"localhost", "port":port, "password":password}]}
            }]})
        };
        let a = profile(443, "one");
        let b = profile(443, "two");
        let mut other = profile(8443, "three");
        other["remarks"] = json!("x".repeat(513));
        for body in [
            json!([a, null, other, b, other]),
            json!([b, null, other, a, other]),
        ] {
            let parsed = crate::parse(body.to_string()).unwrap();
            assert_eq!(parsed.nodes.len(), 1);
            assert_eq!(parsed.nodes[0].name, "localhost:8443");
            assert!(parsed.warning.unwrap().contains("[1, 2, 4]"));
        }
    }

    #[test]
    fn empty_unsupported_and_broken_arrays_fail_without_provider_data() {
        for body in [
            "[]",
            r#"[{"outbounds":[{"protocol":"secret"}]}]"#,
            r#"[{"remarks":"secret"},"#,
        ] {
            let err = crate::parse(body).unwrap_err();
            assert!(!format!("{err:?}").contains("secret"));
        }
    }

    #[test]
    fn restricted_sniffing_never_falls_back_to_tun_overrides() {
        for policy in [
            json!({}),
            json!({"enabled":false}),
            json!({"enabled":true,"metadataOnly":true}),
            json!({"enabled":true,"domainsExcluded":"example.test"}),
            json!({"enabled":true,"ipsExcluded":["127.0.0.1"]}),
            json!({"enabled":true,"RouteOnly":true,"destOverride":["tls"]}),
        ] {
            let profile = json!({"inbounds":[{"protocol":"socks","sniffing":policy}]});
            assert_eq!(sniffing(&profile), Some(json!({"enabled":false})));
        }
    }

    #[test]
    fn keeps_outbound_content_and_drops_routing_infrastructure() {
        let body = json!({
            "inbounds": [{"protocol":"socks", "sniffing":{"enabled":true, "destOverride":"HTTPS,quic"}}],
            "outbounds": [
                { "tag": "proxy-a", "protocol": "vless", "settings": { "vnext": [{ "address": "a.example.com", "port": 443, "users": [{ "id": "u", "encryption": "none" }] }] }, "streamSettings": { "network": "tcp", "security": "none" }, "mux": { "enabled": true } },
                { "tag": "direct", "protocol": "freedom", "settings": {} },
                { "tag": "block", "protocol": "blackhole", "settings": {} }
            ]
        })
        .to_string();
        let (nodes, _) = parse(&body).expect("parse");
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].name, "proxy-a");
        assert_eq!(nodes[0].endpoint, "a.example.com:443");
        assert_eq!(
            nodes[0].sniffing,
            Some(json!({"enabled":true, "destOverride":["tls"], "routeOnly":false}))
        );
        // tp-xrayconf owns the tag.
        assert!(nodes[0].outbound.get("tag").is_none());
        // Preserve the user's mux configuration.
        assert_eq!(nodes[0].outbound["mux"]["enabled"], json!(true));
    }

    #[test]
    fn unsupported_protocol_reports_index_without_raw_credentials() {
        let body = json!({
            "outbounds": [
                { "tag": "ok", "protocol": "vless", "settings": { "vnext": [{ "address": "a.com", "port": 443 }] } },
                { "tag": "weird", "protocol": "wireguard", "settings": {} }
            ]
        })
        .to_string();
        let err = parse(&body).expect_err("expected an error");
        let detail = err.detail.expect("error detail");
        assert_eq!(detail["index"], json!(2));
        assert!(detail.get("raw").is_none());
    }

    #[test]
    fn single_object_keeps_unnamed_ipv6_identity() {
        let body = json!({"outbounds": [{
            "protocol": "http", "settings": {"servers": [{"address":"::1", "port":8080}]}
        }]})
        .to_string();
        let parsed = crate::parse(body).unwrap();
        assert_eq!(parsed.nodes[0].id, node_id("http", "::1", 8080, "::1:8080"));
        assert!(parsed.warning.is_none());
    }

    #[test]
    fn no_outbounds_is_an_error() {
        assert!(parse("{\"inbounds\":[]}").is_err());
        assert!(parse("not json").is_err());
    }
}
