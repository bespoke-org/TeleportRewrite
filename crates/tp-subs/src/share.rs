//! Rebuild links from the saved outbound. Never retain a second copy of imported credentials.
use crate::{xray_json, ParsedNode};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use tp_contract::error::{bad_request, ErrorBody};

const ESCAPE: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
const PREFIX: &str = "teleport://portal/";

pub fn share_link(node: &ParsedNode) -> Result<String, ErrorBody> {
    // Native links cannot express every Xray option. Verify the complete config, not just
    // the ID, before giving a link to another client.
    if let Some(link) = native_link(node) {
        if link.is_ascii()
            && crate::parse(&link).is_ok_and(|parsed| parsed.nodes == std::slice::from_ref(node))
        {
            return Ok(link);
        }
    }

    if !node.outbound.is_object() {
        return Err(bad_request("Invalid stored portal"));
    }
    let mut profile = node.outbound.clone();
    if node.protocol == "balancer" {
        profile["remarks"] = json!(node.name);
    } else {
        profile["tag"] = json!(node.name);
        profile = json!({"outbounds": [profile]});
    }
    let link = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(profile.to_string()));
    if parse_portal(&link).as_ref() != Some(node) {
        return Err(bad_request(
            "Cannot export this portal without changing its configuration",
        ));
    }
    Ok(link)
}

pub(super) fn parse_portal(line: &str) -> Option<ParsedNode> {
    // Parse as Xray, never as an arbitrary nested link or a trusted serialized node.
    let bytes = URL_SAFE_NO_PAD.decode(line.strip_prefix(PREFIX)?).ok()?;
    let (mut nodes, warning) = xray_json::parse(std::str::from_utf8(&bytes).ok()?).ok()?;
    if nodes.len() != 1 || warning.is_some() {
        return None;
    }
    nodes.pop()
}

fn native_link(node: &ParsedNode) -> Option<String> {
    let settings = &node.outbound["settings"];
    let stream = &node.outbound["streamSettings"];
    let vnext = &settings["vnext"][0];
    let account = &vnext["users"][0];
    let server = &settings["servers"][0];
    let name = utf8_percent_encode(&node.name, ESCAPE);
    let endpoint = &node.endpoint;
    let network = stream["network"].as_str()?;
    let security = stream["security"].as_str()?;
    let transport = &stream[format!("{network}Settings")];
    let tls = &stream[format!("{security}Settings")];
    let host = transport["host"]
        .as_str()
        .or_else(|| transport["host"][0].as_str());
    let alpn = tls["alpn"].as_array().map(|list| {
        list.iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(",")
    });
    let (scheme, secret) = match node.protocol.as_str() {
        "shadowsocks" => {
            let auth = format!(
                "{}:{}",
                server["method"].as_str()?,
                server["password"].as_str()?
            );
            return Some(format!(
                "ss://{}@{endpoint}#{name}",
                URL_SAFE_NO_PAD.encode(auth)
            ));
        }
        "vmess" => {
            let fields = json!({
                "v":"2", "ps": node.name, "add":vnext["address"], "port":vnext["port"],
                "id":account["id"], "aid":account["alterId"], "scy":account["security"],
                "net":network, "tls":security, "host":host, "path":transport["path"],
                "sni":tls["serverName"], "alpn":alpn, "fp":tls["fingerprint"],
                "type":transport["header"]["type"]
            });
            return Some(format!("vmess://{}", STANDARD.encode(fields.to_string())));
        }
        "hysteria" => ("hysteria2", transport["auth"].as_str()?),
        "trojan" => ("trojan", server["password"].as_str()?),
        "vless" => ("vless", account["id"].as_str()?),
        _ => return None,
    };
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    let mut add = |key: &str, value: &Value| {
        if let Some(text) = value.as_str().filter(|s| !s.is_empty()) {
            query.append_pair(key, text);
        }
    };
    add("sni", &tls["serverName"]);
    add("fp", &tls["fingerprint"]);
    if scheme == "hysteria2" {
        add("pinSHA256", &tls["pinnedPeerCertSha256"]);
        let mask = &stream["finalmask"]["udp"][0];
        add("obfs", &mask["type"]);
        add("obfs-password", &mask["settings"]["password"]);
    } else {
        add("encryption", &account["encryption"]);
        add("flow", &account["flow"]);
        add("type", &stream["network"]);
        add("security", &stream["security"]);
        add("pbk", &tls["publicKey"]);
        add("sid", &tls["shortId"]);
        add("spx", &tls["spiderX"]);
        add("vcn", &tls["verifyPeerCertByName"]);
        add("pcs", &tls["pinnedPeerCertSha256"]);
        add("path", &transport["path"]);
        add("mode", &transport["mode"]);
        add("serviceName", &transport["serviceName"]);
        add("headerType", &transport["header"]["type"]);
        add("key", &transport["key"]);
        add("quicSecurity", &transport["security"]);
        if let Some(host) = host {
            query.append_pair("host", host);
        }
        if let Some(alpn) = alpn {
            query.append_pair("alpn", &alpn);
        }
        if tls["allowInsecure"] == true {
            query.append_pair("allowInsecure", "1");
        }
        if let Some(extra) = transport.get("extra") {
            query.append_pair("extra", &extra.to_string());
        }
        if let Some(mask) = stream.get("finalmask") {
            query.append_pair("fm", &mask.to_string());
        }
    }
    let secret = utf8_percent_encode(secret, ESCAPE);
    Some(format!(
        "{scheme}://{secret}@{endpoint}?{}#{name}",
        query.finish()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;

    #[test]
    fn native_links_reimport_with_identical_credentials_and_transport() {
        let vmess = STANDARD.encode(r#"{"add":"vm.example","port":443,"id":"demo","net":"ws","path":"/path","tls":"tls","ps":"Demo"}"#);
        for link in [
            "vless://demo@[::1]:443?security=tls&encryption=none&type=ws&host=a.example&path=%2Fx%3Fy%3D1#A%20B",
            "vless://demo@a.example:443?security=reality&pbk=example&type=xhttp&mode=stream-one&extra=%7B%22xPaddingBytes%22%3A1%7D#A",
            "trojan://demo%40x%23y@a.example:443?security=tls&alpn=h2,http%2F1.1#B",
            "ss://aes-128-gcm:demo@a.example:443#C",
            "hysteria2://demo@a.example:443?obfs=salamander&obfs-password=test#D",
            &format!("vmess://{vmess}"),
        ] {
            let original = parse(link).unwrap();
            let shared = share_link(&original.nodes[0]).unwrap();
            assert!(!shared.starts_with(PREFIX));
            assert_eq!(parse(shared).unwrap().nodes,original.nodes);
        }
    }

    #[test]
    fn xray_link_only_contains_the_requested_portal() {
        let original = parse(r#"{"outbounds":[
            {"protocol":"vless","settings":{"vnext":[{"address":"a.example","port":443}]},"mux":{"enabled":false}},
            {"protocol":"trojan","settings":{"servers":[{"address":"other.example","port":8443,"password":"other-secret"}]}}
        ]}"#).unwrap();
        let link = share_link(&original.nodes[0]).unwrap();
        let payload = URL_SAFE_NO_PAD
            .decode(link.strip_prefix(PREFIX).unwrap())
            .unwrap();
        assert!(!String::from_utf8(payload).unwrap().contains("other-secret"));
        assert_eq!(parse(link).unwrap().nodes, original.nodes[..1]);
        assert!(parse("teleport://portal/not-a-config").is_err());
    }
}
