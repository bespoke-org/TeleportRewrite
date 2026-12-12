//! Parse Xray JSON subscriptions exported by self-hosted panels.
//!
//! Read Xray configuration JSON with a top-level outbounds list. These outbound objects already use Xray's
//! field names. Preserve them as supplied except for tag, which tp-xrayconf assigns.
//!
//! Skip freedom, blackhole and dns infrastructure outbounds; they cannot be selected as servers. Reject
//! other unknown protocols instead of returning an incomplete node list.

use serde_json::{json, Value};

use tp_contract::error::{bad_request, ErrorBody};

use crate::{endpoint_of, node_id, snippet, ParsedNode, Where};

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

        if matches!(protocol.as_str(), "freedom" | "blackhole" | "dns") {
            continue;
        }
        nodes.push(convert(outbound, &protocol).map_err(|reason| {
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

fn convert(outbound: &Value, protocol: &str) -> Result<ParsedNode, String> {
    let (address, port) = endpoint_from_settings(outbound, protocol)?;
    let port = u16::try_from(port).map_err(|_| format!("port out of range: {port}"))?;
    let name = outbound
        .get("tag")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    let name = if name.trim().is_empty() {
        format!("{address}:{port}")
    } else {
        name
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
fn endpoint_from_settings(outbound: &Value, protocol: &str) -> Result<(String, u32), String> {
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
    Ok((address, port as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn no_outbounds_is_an_error() {
        assert!(parse("{\"inbounds\":[]}").is_err());
        assert!(parse("not json").is_err());
    }
}
