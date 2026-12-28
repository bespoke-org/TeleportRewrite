use crate::{xray_json::field, Subscription};
use tp_contract::error::{bad_request, ErrorBody};

/// The two importers disagree on implicit TLS and use different SNI fallbacks.
/// Check the resulting outbound, including JSON balancer members, before saving or probing.
pub fn require_explicit_security(parsed: &Subscription) -> Result<(), ErrorBody> {
    let ambiguous =
        || bad_request("Cannot safely migrate this transport. Check TLS and server names.");
    for node in &parsed.nodes {
        if matches!(node.protocol.as_str(), "trojan" | "vless") {
            if let Some(link) = &node.original_link {
                let url = url::Url::parse(link).map_err(|_| ambiguous())?;
                let mut sni = false;
                let mut fallback = false;
                let mut security = false;
                for (key, value) in url.query_pairs() {
                    match key.to_ascii_lowercase().as_str() {
                        "peer" | "host" => fallback = true,
                        "sni" if key == "sni" && !sni && !value.is_empty() => sni = true,
                        "security" if key == "security" && !security => {
                            security = true;
                        }
                        "security" | "sni" => return Err(ambiguous()),
                        _ => {}
                    }
                }
                if !security || (fallback && !sni) {
                    return Err(ambiguous());
                }
            }
        }
        let group = field(&node.outbound, "outbounds").map_err(|_| ambiguous())?;
        let outbounds = if group.is_null() {
            std::slice::from_ref(&node.outbound)
        } else {
            // The renderer treats objects with a protocol as single proxies even when
            // they carry an extra outbounds field. Never inspect a different object.
            if node.outbound.get("protocol").is_some() {
                return Err(ambiguous());
            }
            group
                .as_array()
                .filter(|items| !items.is_empty())
                .ok_or_else(ambiguous)?
                .as_slice()
        };
        for outbound in outbounds {
            let protocol = field(outbound, "protocol")
                .map_err(|_| ambiguous())?
                .as_str()
                .ok_or_else(ambiguous)?;
            let stream = field(outbound, "streamSettings").map_err(|_| ambiguous())?;
            let tls = field(stream, "tlsSettings").map_err(|_| ambiguous())?;
            let insecure = field(tls, "allowInsecure").map_err(|_| ambiguous())?;
            if !insecure.is_null() && insecure.as_bool() != Some(false) {
                return Err(ambiguous());
            }
            if protocol.eq_ignore_ascii_case("trojan") || protocol.eq_ignore_ascii_case("vless") {
                let security = field(stream, "security").map_err(|_| ambiguous())?;
                if !matches!(security.as_str(), Some("tls" | "reality")) {
                    return Err(ambiguous());
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn migration_rejects_plaintext_even_if_the_proxy_has_an_extra_group_field() {
        let feed = crate::parse(r#"{"outbounds":[{"protocol":"trojan","settings":{"servers":[{"address":"portal.test","port":443}]},"outbounds":[]}]}"#).unwrap();
        assert!(require_explicit_security(&feed).is_err());
    }

    #[test]
    fn migration_rejects_explicit_plaintext_vless() {
        let feed = crate::parse("vless://demo@site.invalid:443?security=none").unwrap();
        assert!(require_explicit_security(&feed).is_err());
    }

    #[test]
    fn migration_checks_security_of_every_xray_member() {
        let mut feed = crate::parse("trojan://demo@site.invalid:443?security=tls").unwrap();
        let first = feed.nodes[0].outbound.clone();
        feed.nodes[0].original_link = None;
        for member in [
            serde_json::json!({"protocol":"Trojan"}),
            serde_json::json!({"protocol":"vless","StreamSettings":{"security":"tls","TLSSettings":{"AllowInsecure":true}}}),
            serde_json::json!({"protocol":"vless","streamSettings":{"security":"tls","Security":"none"}}),
        ] {
            feed.nodes[0].outbound = serde_json::json!({"outbounds":[first,member]});
            assert!(require_explicit_security(&feed).is_err());
        }
    }

    #[test]
    fn migration_requires_unambiguous_transport() {
        for (options, safe) in [
            ("type=tcp", false),
            ("security=tls", true),
            ("security=tls&host=front.invalid", false),
            ("security=tls&host=front.invalid&sni=site.invalid", true),
            ("security=tls&allowInsecure=1", false),
            ("security=tls&SECURITY=none", false),
        ] {
            let feed = crate::parse(format!("trojan://demo@site.invalid:443?{options}").as_bytes())
                .unwrap();
            assert_eq!(require_explicit_security(&feed).is_ok(), safe, "{options}");
        }
    }
}
