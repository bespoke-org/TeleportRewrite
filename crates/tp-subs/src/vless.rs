//! VLESS link options beyond the common stream fields. Keep the original JSON
//! types (including explicit zeros) but limit links to supported settings.
use std::collections::HashMap;

use serde_json::{json, Value};

// Bound the allocation Xray makes per request, independently of server header limits.
const MAX_PADDING: i32 = 64 * 1024;

pub(super) fn apply_options(
    query: &HashMap<String, String>,
    stream: &mut Value,
) -> Result<(), &'static str> {
    if stream["tlsSettings"]["allowInsecure"] == true {
        return Err("VLESS requires certificate verification");
    }
    for (key, field) in [
        ("vcn", "verifyPeerCertByName"),
        ("pcs", "pinnedPeerCertSha256"),
    ] {
        if let Some(value) = query.get(key).filter(|v| !v.is_empty()) {
            if stream["security"] != "tls" {
                return Err("vcn and pcs require TLS");
            }
            if key == "pcs" {
                crate::validate_pins(value)?;
            } else if value.split(',').any(|name| name.trim().is_empty()) {
                return Err("empty certificate name in vcn");
            }
            stream["tlsSettings"][field] = json!(value);
        }
    }

    if query.contains_key("xmux") || query.contains_key("xpaddingbytes") {
        return Err("place xmux and xPaddingBytes inside XHTTP extra");
    }
    if stream["network"] == "xhttp"
        && !matches!(
            stream["xhttpSettings"]["mode"].as_str(),
            Some("auto" | "stream-one" | "stream-up" | "packet-up")
        )
    {
        return Err("unsupported XHTTP mode");
    }
    if let Some(raw) = query.get("extra") {
        if stream["network"] != "xhttp" {
            return Err("extra requires XHTTP");
        }
        let extra: Value = serde_json::from_str(raw).map_err(|_| "invalid XHTTP extra JSON")?;
        for (key, value) in extra.as_object().ok_or("expected XHTTP extra object")? {
            match key.as_str() {
                "xPaddingBytes" => {
                    if !matches!(range(value), Some((1.., ..=MAX_PADDING) | (0, 0))) {
                        return Err("invalid XHTTP padding (maximum 64 KiB)");
                    }
                }
                // Preserve XMUX verbatim. Xray validates its ranges and combinations.
                "xmux" if value.is_object() => {}
                _ => return Err("invalid or unsupported XHTTP extra setting"),
            }
        }
        stream["xhttpSettings"]["extra"] = extra;
    }
    if let Some(raw) = query.get("fm") {
        let mask = serde_json::from_str(raw).map_err(|_| "invalid FinalMask JSON")?;
        let tcp_tls = matches!(
            (stream["network"].as_str(), stream["security"].as_str()),
            (Some("tcp" | "grpc" | "xhttp"), Some("tls" | "reality"))
                | (Some("ws" | "httpupgrade"), Some("tls"))
        );
        // An h3-only XHTTP client dials UDP, bypassing TCP masks.
        let http3 = stream["network"] == "xhttp" && stream["tlsSettings"]["alpn"] == json!(["h3"]);
        if !tcp_tls || http3 || !valid_fragment(&mask) {
            return Err("expected one tlshello fragment on a TCP transport with TLS or REALITY");
        }
        stream["finalmask"] = mask;
    }
    Ok(())
}

// Xray accepts both integers and strings such as "50-150".
fn range(value: &Value) -> Option<(i32, i32)> {
    let (min, max) = if let Some(s) = value.as_str() {
        let (a, b) = s.split_once('-').unwrap_or((s, s));
        (a.parse().ok()?, b.parse().ok()?)
    } else {
        let n = i32::try_from(value.as_i64()?).ok()?;
        (n, n)
    };
    (min >= 0 && min <= max).then_some((min, max))
}

fn valid_fragment(mask: &Value) -> bool {
    let Some([fragment]) = mask["tcp"].as_array().map(Vec::as_slice) else {
        return false;
    };
    let settings = &fragment["settings"];
    mask.as_object().is_some_and(|m| m.len() == 1)
        && fragment.as_object().is_some_and(|m| m.len() == 2)
        && fragment["type"] == "fragment"
        && settings["packets"] == "tlshello"
        && settings.as_object().is_some_and(|m| {
            m.keys()
                .all(|k| matches!(k.as_str(), "packets" | "length" | "delay" | "maxSplit"))
        })
        && matches!(range(&settings["length"]), Some((1.., _)))
        && ["delay", "maxSplit"]
            .iter()
            .all(|k| settings.get(k).is_none_or(|v| range(v).is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use url::Url;

    const LINK: &str = "vless://secret@proxy.test:443";

    #[test]
    fn encoded_links_match_xray_profiles() {
        let extra = json!({"xPaddingBytes":"50-150","xmux":{"maxConcurrency":"4-8",
            "maxConnections":0,"cMaxReuseTimes":0,"hKeepAlivePeriod":0,"hMaxReusableSecs":"60-120"}});
        let mask = json!({"tcp":[{"type":"fragment","settings":{"packets":"tlshello","length":"10-20","delay":0}}]});
        let pin = "ab".repeat(32);
        let mut xhttp = Url::parse(&format!("{LINK}?type=xhttp&security=reality&host=cdn.test&path=%2Fup&mode=stream-one&sni=server.test&pbk=key&sid=abcd#XHTTP")).unwrap();
        xhttp
            .query_pairs_mut()
            .append_pair("extra", &extra.to_string());
        let mut ws = Url::parse(&format!("{LINK}?type=ws&host=cdn.test&path=%2Fws&security=tls&sni=front.test&fp=firefox&alpn=http%2F1.1&vcn=server.test&pcs={pin}#WS")).unwrap();
        ws.query_pairs_mut().append_pair("fm", &mask.to_string());

        let mut links = crate::parse(STANDARD.encode(format!("{xhttp}\n{ws}"))).unwrap();
        assert_eq!(links.nodes[0].original_link.take(), Some(xhttp.to_string()));
        assert_eq!(links.nodes[1].original_link.take(), Some(ws.to_string()));
        let settings = json!({"vnext":[{"address":"proxy.test","port":443,
            "users":[{"id":"secret","encryption":"none","level":0}]}]});
        let profiles = json!([
            {"remarks":"XHTTP","outbounds":[{"protocol":"vless","settings":settings,
                "streamSettings":{"network":"xhttp","security":"reality",
                    "realitySettings":{"publicKey":"key","shortId":"abcd","serverName":"server.test",
                        "fingerprint":"chrome","spiderX":"/","show":false},
                    "xhttpSettings":{"host":"cdn.test","path":"/up","mode":"stream-one","extra":extra}}}]},
            {"remarks":"WS","outbounds":[{"protocol":"vless","settings":settings,
                "streamSettings":{"network":"ws","security":"tls","finalmask":mask,
                    "wsSettings":{"host":"cdn.test","path":"/ws"},
                    "tlsSettings":{"serverName":"front.test","fingerprint":"firefox","alpn":["http/1.1"],
                        "verifyPeerCertByName":"server.test","pinnedPeerCertSha256":pin,"allowInsecure":false}}}]}
        ]);
        assert_eq!(
            links.nodes,
            crate::parse(profiles.to_string()).unwrap().nodes
        );
    }

    #[test]
    fn padding_can_exceed_the_default_server_header_limit() {
        let link =
            format!(r#"{LINK}?type=xhttp&extra={{"xPaddingBytes":"9000-12000"}}&meta=a&meta=b"#);
        let node = crate::parse_links(&link).unwrap().remove(0);
        assert_eq!(
            node.outbound["streamSettings"]["xhttpSettings"]["extra"]["xPaddingBytes"],
            "9000-12000"
        );
    }

    #[test]
    fn malformed_options_fail_without_echoing_the_link() {
        for query in [
            "mux=1",
            "xudpProxyUDP443=reject",
            "security=tls&vcn=a&VCN=b",
            r#"type=xhttp&security=tls&alpn=h3&fm={"tcp":[{"type":"fragment","settings":{"packets":"tlshello","length":10}}]}"#,
            "type=xhttp&mode=bogus",
            "type=xhttp&xmux=%7B%7D",
            r#"type=xhttp&extra={"xPaddingBytes":"1-2147483647"}"#,
            r#"type=kcp&security=tls&fm={"tcp":[{"type":"fragment","settings":{"packets":"tlshello","length":10}}]}"#,
            r#"type=ws&security=reality&pbk=key&fm={"tcp":[{"type":"fragment","settings":{"packets":"tlshello","length":10}}]}"#,
            "type=ws&extra=%7B%7D",
            "type=xhttp&extra=%7B",
            r#"type=xhttp&extra={"xPaddingBytes":"0-10"}"#,
            r#"type=xhttp&extra={"xmux":[]}"#,
            r#"type=xhttp&extra={"downloadSettings":{}}"#,
            "security=tls&pcs=short",
            "security=tls&allowInsecure=1",
            "vcn=server.test",
            "security=tls&fm=[]",
            r#"security=tls&fm={"tcp":[{"type":"fragment","settings":{"packets":"tlshello","length":0}}]}"#,
        ] {
            let err = crate::parse_links(&format!("{LINK}\n{LINK}?{query}")).unwrap_err();
            assert!(err.message.contains("line 2"), "{err:?}");
            assert!(!format!("{err:?}").contains("secret"));
        }
    }
}
