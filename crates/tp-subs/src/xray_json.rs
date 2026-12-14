//! Parse Xray JSON subscriptions exported by self-hosted panels.
//!
//! Read Xray configuration JSON with a top-level outbounds list. These outbound objects already use Xray's
//! field names. Preserve them as supplied except for tag, which tp-xrayconf assigns.
//!
//! Skip freedom, blackhole and dns infrastructure outbounds; they cannot be selected as servers. Reject
//! an unsupported profile as a unit so the picker never exposes individual balancer members.

use serde_json::{json, Value};
use std::collections::HashMap;

use tp_contract::error::{bad_request, ErrorBody};

use crate::{endpoint_of, node_id, snippet, ParsedNode, Where};

pub(crate) fn parse_array(body: &str) -> Result<(Vec<ParsedNode>, Option<String>), ErrorBody> {
    let profiles: Vec<Value> = serde_json::from_str(body).map_err(|err| {
        bad_request(format!(
            "Invalid Xray profile array at line {}, column {}",
            err.line(),
            err.column()
        ))
    })?;
    // Two different configurations with the same ID would silently trade places on reorder.
    // Keep exact duplicates once and skip ambiguous IDs rather than choosing by array order.
    let mut first_by_id = HashMap::new();
    let candidates: Vec<_> = profiles.iter().map(single_proxy).collect();
    for (index, candidate) in candidates.iter().enumerate() {
        if let Some(node) = candidate {
            let first = first_by_id.entry(node.id.clone()).or_insert(Some(index));
            if first.is_some_and(|i| candidates[i] != *candidate) {
                *first = None;
            }
        }
    }

    let mut nodes = Vec::new();
    let mut skipped = Vec::new();
    for (index, candidate) in candidates.into_iter().enumerate() {
        match candidate {
            Some(node) => match first_by_id[&node.id] {
                Some(first) if first == index => nodes.push(node),
                Some(_) => continue,
                None => skipped.push(index + 1),
            },
            None => skipped.push(index + 1),
        }
    }
    // Bound the notice even when a large subscription contains mostly unsupported profiles.
    let warning = (!skipped.is_empty()).then(|| {
        let positions = &skipped[..skipped.len().min(20)];
        let more = if skipped.len() > positions.len() {
            " …"
        } else {
            ""
        };
        format!(
            "Skipped Xray profiles (unsupported, invalid or ambiguous) at positions {positions:?}{more} ({} total)",
            skipped.len()
        )
    });
    if nodes.is_empty() {
        return Err(bad_request(
            warning.unwrap_or_else(|| "Empty Xray profile array".into()),
        ));
    }
    Ok((nodes, warning))
}

fn single_proxy(profile: &Value) -> Option<ParsedNode> {
    if profile
        .pointer("/routing/balancers")
        .is_some_and(|b| b.as_array().is_none_or(|a| !a.is_empty()))
    {
        return None;
    }
    let mut proxy = None;
    for outbound in profile.get("outbounds")?.as_array()? {
        let protocol = outbound.get("protocol")?.as_str()?.to_ascii_lowercase();
        if is_infrastructure(&protocol) {
            continue;
        }
        if proxy.is_some() {
            return None;
        }
        let name = display_name(profile.get("remarks")).or_else(|| {
            display_name(outbound.get("tag")).filter(|s| !s.eq_ignore_ascii_case("proxy"))
        });
        let node = convert(outbound, &protocol, name.unwrap_or_default()).ok()?;
        if node.endpoint.len() > 512 || node.endpoint.chars().any(char::is_control) {
            return None;
        }
        proxy = Some(node);
    }
    proxy
}

fn display_name(value: Option<&Value>) -> Option<&str> {
    let name = value?.as_str()?.trim();
    (!name.is_empty() && name.len() <= 512 && !name.chars().any(char::is_control)).then_some(name)
}

fn is_infrastructure(protocol: &str) -> bool {
    matches!(protocol, "freedom" | "blackhole" | "dns")
}

pub(crate) fn parse(body: &str) -> Result<Vec<ParsedNode>, ErrorBody> {
    let document: Value = serde_json::from_str(body).map_err(|err| {
        bad_request(format!("Xray subscription contains invalid JSON: {err}"))
            .with_detail(json!({ "reason": err.to_string() }))
    })?;

    let outbounds = document
        .get("outbounds")
        .and_then(Value::as_array)
        .ok_or_else(|| bad_request("Xray JSON subscription has no outbounds array"))?;
    if outbounds.is_empty() {
        return Err(bad_request(
            "Xray JSON subscription has an empty outbounds array",
        ));
    }

    let mut nodes = Vec::new();
    for (index, outbound) in outbounds.iter().enumerate() {
        let protocol = outbound
            .get("protocol")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                crate::entry_error(
                    Where::Index(index + 1, &snippet(&outbound.to_string(), 160)),
                    "outbound is missing protocol",
                )
            })?
            .to_ascii_lowercase();

        if is_infrastructure(&protocol) {
            continue;
        }
        let name = outbound
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or_default();
        nodes.push(convert(outbound, &protocol, name).map_err(|reason| {
            crate::entry_error(
                Where::Index(index + 1, &snippet(&outbound.to_string(), 160)),
                reason,
            )
        })?);
    }

    if nodes.is_empty() {
        return Err(bad_request(
            "Xray JSON subscription contains no node outbounds (only freedom/blackhole/dns)",
        ));
    }
    Ok(nodes)
}

fn convert(outbound: &Value, protocol: &str, name: &str) -> Result<ParsedNode, String> {
    let (address, port) = endpoint_from_settings(outbound, protocol)?;
    let port = u16::try_from(port).map_err(|_| format!("port out of range: {port}"))?;
    if port == 0 || address.trim().is_empty() {
        return Err("invalid server address or port".to_string());
    }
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

    Ok(ParsedNode {
        id: node_id(protocol, &address, port, &name),
        name,
        protocol: protocol.to_string(),
        endpoint: endpoint_of(&address, port),
        outbound: content,
    })
}

/// Read the first server's address and port from settings. VMess and VLESS use vnext; Trojan, Shadowsocks,
/// SOCKS and HTTP use servers.
fn endpoint_from_settings(outbound: &Value, protocol: &str) -> Result<(String, u64), String> {
    let settings = outbound
        .get("settings")
        .ok_or("outbound is missing settings")?;
    let list_key = match protocol {
        "vmess" | "vless" => "vnext",
        "trojan" | "shadowsocks" | "ss" | "socks" | "http" => "servers",
        other => {
            return Err(format!(
                "unsupported protocol: {other} (expected vmess/vless/trojan/shadowsocks/socks/http)"
            ))
        }
    };
    let first = settings
        .get(list_key)
        .and_then(Value::as_array)
        .and_then(|list| list.first())
        .ok_or_else(|| format!("no server in settings.{list_key}"))?;
    let address = first
        .get("address")
        .and_then(Value::as_str)
        .ok_or("server is missing address")?
        .to_string();
    let port = first
        .get("port")
        .and_then(Value::as_u64)
        .ok_or("server is missing port")?;
    Ok((address, port))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for body in [json!([a, other, b, other]), json!([b, other, a, other])] {
            let parsed = crate::parse(body.to_string()).unwrap();
            assert_eq!(parsed.nodes.len(), 1);
            assert_eq!(parsed.nodes[0].name, "localhost:8443");
            assert!(parsed.warning.unwrap().contains("[1, 3]"));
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
    fn keeps_outbound_content_and_drops_routing_infrastructure() {
        let body = json!({
            "outbounds": [
                { "tag": "proxy-a", "protocol": "vless", "settings": { "vnext": [{ "address": "a.example.com", "port": 443, "users": [{ "id": "u", "encryption": "none" }] }] }, "streamSettings": { "network": "tcp", "security": "none" }, "mux": { "enabled": true } },
                { "tag": "direct", "protocol": "freedom", "settings": {} },
                { "tag": "block", "protocol": "blackhole", "settings": {} }
            ]
        })
        .to_string();
        let nodes = parse(&body).expect("parse");
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].name, "proxy-a");
        assert_eq!(nodes[0].endpoint, "a.example.com:443");
        // tp-xrayconf owns the tag.
        assert!(nodes[0].outbound.get("tag").is_none());
        // Preserve the user's mux configuration.
        assert_eq!(nodes[0].outbound["mux"]["enabled"], json!(true));
    }

    #[test]
    fn unsupported_protocol_reports_index_and_raw() {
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
        assert!(detail["raw"]
            .as_str()
            .is_some_and(|raw| raw.contains("wireguard")));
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
