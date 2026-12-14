//! Hysteria 2 uses a flat proxy endpoint and authenticates in the QUIC transport.
use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use url::{Position, Url};

use crate::{assemble, ParsedNode};

pub(super) fn parse_link(line: &str) -> Result<ParsedNode, &'static str> {
    let url = Url::parse(line).map_err(|_| "expected a Hysteria 2 URL with a single port")?;
    let host = url
        .host_str()
        .ok_or("missing hostname")?
        .trim_matches(['[', ']']);
    let port = url.port().unwrap_or(443);
    if port == 0 || !matches!(url.path(), "" | "/") {
        return Err("invalid Hysteria 2 port or path");
    }

    // Decode the entire userinfo so user:password and escaped colons both survive.
    let userinfo = url[Position::BeforeUsername..Position::BeforeHost]
        .strip_suffix('@')
        .ok_or("missing Hysteria 2 authentication")?;
    let auth = percent_decode_str(userinfo)
        .decode_utf8()
        .map_err(|_| "invalid Hysteria 2 authentication encoding")?;
    let mut tls = json!({"serverName": host, "alpn": ["h3"]});
    let mut obfs = None;
    let mut password = None;
    for (key, value) in url.query_pairs() {
        match key.to_ascii_lowercase().as_str() {
            "sni" if !value.is_empty() => tls["serverName"] = json!(value),
            "pinsha256" => tls["pinnedPeerCertSha256"] = json!(value),
            "fp" => tls["fingerprint"] = json!(value),
            "alpn" if value == "h3" => {}
            "insecure" | "allowinsecure" => {
                if value != "0" && !value.eq_ignore_ascii_case("false") {
                    return Err("Hysteria 2 requires certificate verification");
                }
            }
            "obfs" => obfs = Some(value),
            "obfs-password" => password = Some(value),
            _ => return Err("unsupported Hysteria 2 link option"),
        }
    }
    let mut stream = json!({
        "network": "hysteria", "security": "tls", "tlsSettings": tls,
        "hysteriaSettings": {"version": 2, "auth": auth}
    });
    match (obfs.as_deref(), password) {
        (None, None) => {}
        (Some("salamander"), Some(password)) if !password.is_empty() => {
            stream["finalmask"] =
                json!({"udp": [{"type":"salamander", "settings":{"password":password}}]});
        }
        _ => return Err("expected Salamander with an obfuscation password"),
    }
    let name = url
        .fragment()
        .map(|s| percent_decode_str(s).decode_utf8_lossy().into_owned())
        .unwrap_or_default();
    let node = assemble(
        "hysteria",
        host,
        port,
        name,
        json!({"version":2, "address":host, "port":port}),
        stream,
    );
    validate(&node.outbound)?;
    Ok(node)
}

// Xray folds JSON key case. Reject ambiguous settings instead of validating one and using another.
fn field<'a>(object: &'a Value, name: &str) -> Result<&'a Value, &'static str> {
    let mut matching = object
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name));
    match (matching.next(), matching.next()) {
        (None, _) => Ok(&Value::Null),
        (Some((_, value)), None) => Ok(value),
        _ => Err("duplicate Hysteria 2 settings"),
    }
}

pub(super) fn validate(outbound: &Value) -> Result<(), &'static str> {
    if outbound["settings"]["version"] != 2 {
        return Err("only Hysteria version 2 is supported");
    }
    let stream = field(outbound, "streamSettings")?;
    let transport = field(stream, "hysteriaSettings")?;
    if stream["network"] != "hysteria" || stream["security"] != "tls" || transport["version"] != 2 {
        return Err("Hysteria 2 requires the version 2 Hysteria transport with TLS");
    }
    if transport["auth"]
        .as_str()
        .is_none_or(|auth| auth.trim().is_empty() || auth.chars().any(char::is_control))
    {
        return Err("missing or invalid Hysteria 2 authentication");
    }
    if let Some(timeout) = transport.get("udpIdleTimeout") {
        if !matches!(timeout.as_u64(), Some(0 | 2..=600)) {
            return Err("invalid Hysteria 2 UDP idle timeout");
        }
    }
    let quic = field(field(stream, "finalmask")?, "quicParams")?;
    if field(quic, "debug")? == true {
        return Err("QUIC debug logging is unsupported");
    }
    validate_tls(field(stream, "tlsSettings")?)
}

fn validate_tls(tls: &Value) -> Result<(), &'static str> {
    for (key, value) in tls.as_object().into_iter().flatten() {
        match key.to_ascii_lowercase().as_str() {
            "masterkeylog" if value != "" => return Err("TLS key logging is unsupported"),
            "allowinsecure" | "insecure" if value != false => {
                return Err("Hysteria 2 requires certificate verification");
            }
            "alpn" => {
                let protocols = value.as_array().ok_or("invalid ALPN list")?;
                if !protocols.iter().any(|a| a == "h3") {
                    return Err("Hysteria 2 requires h3 ALPN");
                }
            }
            "pinnedpeercertsha256" => {
                for hash in value.as_str().ok_or("invalid certificate pin")?.split(',') {
                    let hash = hash.trim().replace(':', "");
                    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err("invalid SHA-256 certificate pin");
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine};

    #[test]
    fn both_schemes_and_base64_keep_auth_tls_and_obfuscation() {
        let pin = "ab".repeat(32);
        let link = format!("hy2://user:p%40ss%3Aword@[::1]:9443/?sni=server.test&insecure=0&pinSHA256={pin}&obfs=salamander&obfs-password=a%26b#Home%202");
        let node = crate::parse(&link).unwrap().nodes.remove(0);
        let long = link.replacen("hy2://", "Hysteria2://", 1);
        assert_eq!(
            crate::parse(STANDARD.encode(long)).unwrap().nodes,
            std::slice::from_ref(&node)
        );
        assert_eq!(node.name, "Home 2");
        assert_eq!(node.endpoint, "[::1]:9443");
        assert_eq!(node.id, crate::node_id("hysteria", "::1", 9443, "Home 2"));
        assert_eq!(
            node.outbound["settings"],
            json!({"address":"::1", "port":9443, "version":2})
        );
        let stream = &node.outbound["streamSettings"];
        assert_eq!(stream["hysteriaSettings"]["auth"], "user:p@ss:word");
        assert_eq!(
            stream["tlsSettings"],
            json!({"serverName":"server.test", "alpn":["h3"], "pinnedPeerCertSha256":pin})
        );
        assert_eq!(stream["finalmask"]["udp"][0]["settings"]["password"], "a&b");
    }

    #[test]
    fn links_default_to_verified_tls_on_port_443() {
        let node = crate::parse("hy2://proxies:test@server.test")
            .unwrap()
            .nodes
            .remove(0);
        assert_eq!(
            node.outbound["streamSettings"]["hysteriaSettings"]["auth"],
            "proxies:test"
        );
        assert_eq!(node.endpoint, "server.test:443");
        assert_eq!(
            node.outbound["streamSettings"]["tlsSettings"],
            json!({"serverName":"server.test","alpn":["h3"]})
        );
    }

    #[test]
    fn unsupported_links_and_profiles_do_not_disclose_authentication() {
        for link in [
            "hy2://server.test:443",
            "hy2://secret@server.test:0",
            "hy2://secret@server.test:443-445",
            "hy2://secret@server.test?insecure=1",
            "hy2://secret@server.test?pinSHA256=bad",
            "hy2://secret@server.test?obfs=salamander",
            "hy2://secret@server.test?unknown=secret",
        ] {
            let error = crate::parse(link).unwrap_err();
            assert!(!format!("{error:?}").contains("secret"));
            assert_eq!(error.detail.unwrap()["line"], 1);
        }
    }

    #[test]
    fn null_tls_uses_defaults_but_duplicate_stream_settings_are_ambiguous() {
        let mut outbound = parse_link("hy2://test@server.test").unwrap().outbound;
        outbound["streamSettings"]["tlsSettings"] = Value::Null;
        validate(&outbound).unwrap();
        outbound["streamsettings"] = json!({"tlsSettings":{"masterKeyLog":"secret"}});
        assert!(validate(&outbound).is_err());
    }

    #[test]
    fn invalid_outbounds_are_redacted_and_skipped_in_arrays() {
        let good = parse_link("hy2://secret@server.test").unwrap().outbound;
        for (key, value) in [
            ("/settings/version", json!(1)),
            ("/streamSettings/network", json!("tcp")),
            ("/streamSettings/security", json!("none")),
            ("/streamSettings/hysteriaSettings/version", json!(1)),
            ("/streamSettings/hysteriaSettings/auth", json!("")),
            ("/streamSettings/tlsSettings/alpn", json!(["h2"])),
            (
                "/streamSettings/tlsSettings",
                json!({"allowInsecure": true}),
            ),
            (
                "/streamSettings/tlsSettings",
                json!({"masterKeyLog": "secret"}),
            ),
            (
                "/streamSettings/tlsSettings",
                json!({"MasterKeyLog": "secret"}),
            ),
            (
                "/streamSettings/tlsSettings",
                json!({"AllowInsecure": true}),
            ),
            (
                "/streamSettings/hysteriaSettings",
                json!({"version":2, "auth":"secret", "udpIdleTimeout":1}),
            ),
        ] {
            let mut bad = good.clone();
            *bad.pointer_mut(key).unwrap() = value;
            let profile = json!({"outbounds":[bad]});
            let error = crate::parse(profile.to_string()).unwrap_err();
            assert!(!format!("{error:?}").contains("secret"));
            let array = json!([profile, {"remarks":"Good", "outbounds":[good]}]);
            let partial = crate::parse(array.to_string()).unwrap();
            assert_eq!(partial.nodes.len(), 1);
            assert_eq!(partial.nodes[0].name, "Good");
            assert!(partial.warning.unwrap().contains("[1]"));
        }
    }
}
