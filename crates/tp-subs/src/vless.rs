//! VLESS link options beyond the common stream fields. Keep the original JSON
//! types (including explicit zeros) but limit links to supported settings.
use std::collections::HashMap;

use serde_json::{json, Value};

type Query = HashMap<String, String>;

pub(super) fn apply_options(query: &Query, outbound: &mut Value) -> Result<(), &'static str> {
    let stream = &mut outbound["streamSettings"];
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
        let extra = serde_json::from_str(raw).map_err(|_| "invalid XHTTP extra JSON")?;
        validate_extra(&extra)?;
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
    if let Some(mux) = parse_mux(query)? {
        outbound["mux"] = mux;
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

fn validate_extra(extra: &Value) -> Result<(), &'static str> {
    for (key, value) in extra.as_object().ok_or("expected XHTTP extra object")? {
        match key.as_str() {
            // Xray allocates the padding on each request. Bound link values by
            // XHTTP's default server header limit, including during probes.
            "xPaddingBytes" => {
                if !matches!(range(value), Some((1.., ..=8192) | (0, 0))) {
                    return Err("invalid XHTTP padding (maximum 8192 bytes)");
                }
            }
            "xmux" => {
                let mut limits = 0;
                for (name, v) in value.as_object().ok_or("expected XMUX object")? {
                    match name.as_str() {
                        "maxConcurrency" | "maxConnections" => {
                            let (_, max) = range(v).ok_or("invalid XMUX limit")?;
                            limits += usize::from(max > 0);
                        }
                        "cMaxReuseTimes" | "hMaxRequestTimes" | "hMaxReusableSecs"
                            if range(v).is_some() => {}
                        "hKeepAlivePeriod" if v.is_i64() => {}
                        _ => return Err("invalid or unsupported XMUX setting"),
                    }
                }
                if limits > 1 {
                    return Err("XMUX cannot set both maxConcurrency and maxConnections");
                }
            }
            _ => return Err("invalid or unsupported XHTTP extra setting"),
        }
    }
    Ok(())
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

fn parse_mux(query: &Query) -> Result<Option<Value>, &'static str> {
    let enabled = match query.get("mux").map(String::as_str) {
        Some("1" | "true") => true,
        Some("0" | "false") => false,
        Some(_) => return Err("expected mux=1 or mux=0"),
        None if ["concurrency", "xudpconcurrency", "xudpproxyudp443"]
            .iter()
            .any(|key| query.contains_key(*key)) =>
        {
            return Err("Mux and XUDP options require an explicit mux flag");
        }
        None => return Ok(None),
    };
    let mut mux = json!({"enabled":enabled});
    for (key, field) in [
        ("concurrency", "concurrency"),
        ("xudpconcurrency", "xudpConcurrency"),
    ] {
        if let Some(raw) = query.get(key) {
            mux[field] = json!(raw.parse::<i16>().map_err(|_| "invalid Mux concurrency")?);
        }
    }
    if let Some(policy) = query.get("xudpproxyudp443") {
        if !matches!(policy.as_str(), "reject" | "allow" | "skip") {
            return Err("invalid XUDP policy for UDP/443");
        }
        mux["xudpProxyUDP443"] = json!(policy);
    }
    Ok(Some(mux))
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
        let mux =
            json!({"enabled":true,"concurrency":8,"xudpConcurrency":16,"xudpProxyUDP443":"reject"});
        let pin = "ab".repeat(32);
        let mut xhttp = Url::parse(&format!("{LINK}?type=xhttp&security=reality&host=cdn.test&path=%2Fup&mode=stream-one&sni=server.test&pbk=key&sid=abcd#XHTTP")).unwrap();
        xhttp
            .query_pairs_mut()
            .append_pair("extra", &extra.to_string());
        let mut ws = Url::parse(&format!("{LINK}?type=ws&host=cdn.test&path=%2Fws&security=tls&sni=front.test&fp=firefox&alpn=http%2F1.1&vcn=server.test&pcs={pin}#WS")).unwrap();
        ws.query_pairs_mut()
            .append_pair("fm", &mask.to_string())
            .append_pair("mux", "1")
            .append_pair("concurrency", "8")
            .append_pair("xudpConcurrency", "16")
            .append_pair("xudpProxyUDP443", "reject");

        let links = crate::parse(STANDARD.encode(format!("{xhttp}\n{ws}"))).unwrap();
        let settings = json!({"vnext":[{"address":"proxy.test","port":443,
            "users":[{"id":"secret","encryption":"none","level":0}]}]});
        let profiles = json!([
            {"remarks":"XHTTP","outbounds":[{"protocol":"vless","settings":settings,
                "streamSettings":{"network":"xhttp","security":"reality",
                    "realitySettings":{"publicKey":"key","shortId":"abcd","serverName":"server.test",
                        "fingerprint":"chrome","spiderX":"/","show":false},
                    "xhttpSettings":{"host":"cdn.test","path":"/up","mode":"stream-one","extra":extra}}}]},
            {"remarks":"WS","outbounds":[{"protocol":"vless","settings":settings,"mux":mux,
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
    fn omitted_and_disabled_mux_are_distinct() {
        let links = crate::parse_links(&format!("{LINK}?meta=one&meta=two\n{LINK}?mux=0&concurrency=-1&xudpConcurrency=0\n{LINK}?mux=true&xudpProxyUDP443=skip")).unwrap();
        assert!(links[0].outbound.get("mux").is_none());
        assert_eq!(
            links[1].outbound["mux"],
            json!({"enabled":false,"concurrency":-1,"xudpConcurrency":0})
        );
        assert_eq!(
            links[2].outbound["mux"],
            json!({"enabled":true,"xudpProxyUDP443":"skip"})
        );
    }

    #[test]
    fn malformed_options_fail_without_echoing_the_link() {
        for query in [
            "mux=1&Mux=0",
            "mux=bad",
            "mux=1&concurrency=32768",
            "mux=1&xudpProxyUDP443=direct",
            "xudpProxyUDP443=reject",
            "xudpConcurrency=16",
            "concurrency=8",
            r#"type=xhttp&security=tls&alpn=h3&fm={"tcp":[{"type":"fragment","settings":{"packets":"tlshello","length":10}}]}"#,
            "type=xhttp&mode=bogus",
            "type=xhttp&xmux=%7B%7D",
            r#"type=xhttp&extra={"xPaddingBytes":"1-2147483647"}"#,
            r#"type=kcp&security=tls&fm={"tcp":[{"type":"fragment","settings":{"packets":"tlshello","length":10}}]}"#,
            r#"type=ws&security=reality&pbk=key&fm={"tcp":[{"type":"fragment","settings":{"packets":"tlshello","length":10}}]}"#,
            "type=ws&extra=%7B%7D",
            "type=xhttp&extra=%7B",
            r#"type=xhttp&extra={"xPaddingBytes":"0-10"}"#,
            r#"type=xhttp&extra={"xmux":{"maxConcurrency":1,"maxConnections":"1-2"}}"#,
            r#"type=xhttp&extra={"xmux":{"hMaxReusableSecs":"8-3"}}"#,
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
