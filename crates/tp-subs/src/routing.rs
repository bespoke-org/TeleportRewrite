//! Translate only complete TCP policies. Dropping an unsupported exception
//! could make a later direct rule apply to more traffic than intended.
use serde_json::Value;
use std::collections::HashMap;
use std::net::IpAddr;
use tp_contract::model::{TcpAction, TcpMatch, TcpRule};

pub(super) fn rules(profile: &Value, group: bool) -> Vec<TcpRule> {
    parse(profile, group).unwrap_or_default()
}

fn parse(profile: &Value, group: bool) -> Option<Vec<TcpRule>> {
    let routing = &profile["routing"];
    let rules = routing["rules"].as_array()?;
    if rules.is_empty()
        || rules.len() > 256
        || !only(
            routing,
            &["domainStrategy", "domainMatcher", "rules", "balancers"],
        )
        || routing
            .get("domainStrategy")
            .is_some_and(|s| s != "IPIfNonMatch")
    {
        return None;
    }
    let mut tags = HashMap::new();
    for outbound in profile["outbounds"].as_array()? {
        let tag = crate::xray_json::field(outbound, "tag").ok()?;
        if let Some(tag) = tag.as_str() {
            if tag.is_empty() || tags.insert(tag, outbound).is_some() {
                return None;
            }
        }
    }
    // group() has already verified the final catch-all and its balancer.
    let rules = if group {
        &rules[..rules.len() - 1]
    } else {
        rules.as_slice()
    };
    let mut result = Vec::new();
    for (index, rule) in rules.iter().enumerate() {
        if crate::xray_json::field(rule, "network").ok()? == "udp" {
            continue;
        }
        if !only(
            rule,
            &[
                "type",
                "ruleTag",
                "network",
                "outboundTag",
                "domain",
                "ip",
                "protocol",
            ],
        ) || rule.get("type").is_some_and(|t| t != "field")
            || rule
                .get("network")
                .is_some_and(|n| !matches!(n.as_str(), Some("tcp" | "tcp,udp" | "udp,tcp")))
        {
            return None;
        }
        let outbound = *tags.get(rule["outboundTag"].as_str()?)?;
        let action = match outbound["protocol"].as_str()?.to_ascii_lowercase().as_str() {
            "freedom" => {
                if !only(outbound, &["tag", "protocol", "settings"]) {
                    return None;
                }
                let settings = &outbound["settings"];
                if !settings.is_null() && !only(settings, &["domainStrategy", "targetStrategy"]) {
                    return None;
                }
                if settings.get("domainStrategy").is_some()
                    && settings.get("targetStrategy").is_some()
                {
                    return None;
                }
                match settings
                    .get("targetStrategy")
                    .or_else(|| settings.get("domainStrategy"))
                {
                    None => TcpAction::Direct,
                    Some(s) if s == "AsIs" => TcpAction::Direct,
                    Some(s) if s == "UseIP" => TcpAction::DirectIp,
                    _ => return None,
                }
            }
            "blackhole" => {
                if !only(outbound, &["tag", "protocol", "settings"]) {
                    return None;
                }
                let settings = &outbound["settings"];
                if !settings.is_null() && !only(settings, &["response"]) {
                    return None;
                }
                match settings.get("response") {
                    None => TcpAction::Block,
                    Some(r) if r["type"] == "http" => TcpAction::BlockHttp,
                    Some(r) if r["type"] == "none" => TcpAction::Block,
                    _ => return None,
                }
            }
            "dns" => return None,
            _ if !group => TcpAction::Portal,
            _ => return None,
        };
        let matcher = match (rule.get("domain"), rule.get("ip"), rule.get("protocol")) {
            (Some(domains), None, None) => TcpMatch::Domains(tokens(domains, valid_domain)?),
            (None, Some(ips), None) => TcpMatch::Ips(tokens(ips, valid_ip)?),
            (None, None, Some(p)) if p.as_array()?.as_slice() == ["bittorrent"] => {
                TcpMatch::BitTorrent
            }
            (None, None, None) if action == TcpAction::Portal && index + 1 == rules.len() => {
                continue
            }
            _ => return None,
        };
        result.push(TcpRule { matcher, action });
    }
    // A single provider policy determines the resolution strategy for local Direct rules.
    if result.iter().any(|r| r.action == TcpAction::Direct)
        && result.iter().any(|r| r.action == TcpAction::DirectIp)
    {
        return None;
    }
    result
        .iter()
        .any(|r| r.action != TcpAction::Portal)
        .then_some(result)
}

fn only(value: &Value, keys: &[&str]) -> bool {
    value
        .as_object()
        .is_some_and(|fields| fields.keys().all(|key| keys.contains(&key.as_str())))
}

fn tokens(value: &Value, valid: fn(&str) -> bool) -> Option<Vec<String>> {
    let items = value.as_array()?;
    if items.is_empty() {
        return None;
    }
    items
        .iter()
        .map(|item| {
            let token = item.as_str()?;
            valid(token).then(|| token.to_owned())
        })
        .collect()
}

// The daemon checks installed assets. Only internal punctuation is allowed, e.g. geolocation-!cn.
pub fn valid_geosite(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() <= 128
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'!'))
}

// Some GeoIP codes contain a literal @, unlike GeoSite attribute filters.
pub fn valid_geoip(group: &str) -> bool {
    match group.split_once('@') {
        Some((code, suffix)) => group.len() <= 128 && valid_geosite(code) && valid_geosite(suffix),
        None => valid_geosite(group),
    }
}

fn valid_ip(token: &str) -> bool {
    if let Some(group) = token.strip_prefix("geoip:") {
        return valid_geoip(group);
    }
    parse_ip_target(token).is_some()
}

pub fn parse_ip_target(token: &str) -> Option<(IpAddr, Option<u8>)> {
    let (host, prefix) = token
        .split_once('/')
        .map_or((token, None), |(host, bits)| (host, Some(bits)));
    // Xray can treat mapped IPv6 addresses as IPv4, changing the prefix width.
    let ip = host.parse::<IpAddr>().ok()?;
    let max = match ip {
        IpAddr::V4(_) => 32,
        IpAddr::V6(addr) if addr.to_ipv4_mapped().is_none() => 128,
        _ => return None,
    };
    let Some(bits) = prefix else {
        return Some((ip, None));
    };
    let n = bits.parse::<u8>().ok()?;
    (n <= max && bits == n.to_string()).then_some((ip, Some(n)))
}

fn valid_domain(domain: &str) -> bool {
    if let Some(category) = domain.strip_prefix("geosite:") {
        return valid_geosite(category);
    }
    let host = domain
        .strip_prefix("domain:")
        .or_else(|| domain.strip_prefix("full:"))
        .unwrap_or(domain);
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn profile() -> Value {
        let mut domains: Vec<_> = (0..65).map(|i| format!("domain:host-{i}.test")).collect();
        domains.push("geosite:category-ru".into());
        json!({
            "outbounds":[
                {"tag":"up","protocol":"http","settings":{"servers":[{"address":"127.0.0.1","port":8080}]}},
                {"tag":"outside","protocol":"freedom","settings":{"domainStrategy":"UseIP"}},
                {"tag":"deny","protocol":"BLACKHOLE","settings":{"response":{"type":"http"}}}
            ],
            "routing":{"domainStrategy":"IPIfNonMatch","domainMatcher":"hybrid","rules":[
                {"network":"udp","port":443,"outboundTag":"deny"},
                {"protocol":["bittorrent"],"outboundTag":"deny"},
                {"domain":["full:exception.test"],"outboundTag":"up"},
                {"domain":domains,"outboundTag":"outside"},
                {"network":"tcp,udp","outboundTag":"up"}
            ]}
        })
    }

    #[test]
    fn keeps_order_and_tags_without_udp_or_the_default() {
        let mut input = profile();
        let parsed = rules(&input, false);
        assert_eq!(
            parsed.iter().map(|r| r.action).collect::<Vec<_>>(),
            [TcpAction::BlockHttp, TcpAction::Portal, TcpAction::DirectIp]
        );
        assert_eq!(parsed[0].matcher, TcpMatch::BitTorrent);
        let TcpMatch::Domains(domains) = &parsed[2].matcher else {
            panic!()
        };
        assert_eq!(domains.len(), 66);
        assert_eq!(domains.last().unwrap(), "geosite:category-ru");
        input["routing"]["rules"].as_array_mut().unwrap().remove(0);
        assert_eq!(rules(&input, false), parsed);
    }

    #[test]
    fn keeps_geosite_and_ip_exceptions_in_provider_order() {
        let mut input = profile();
        let domains = [
            "geosite:category-Test_1.example",
            "geosite:geolocation-!cn",
            "full:exception.test",
            "plain.test",
        ];
        let ips = [
            "geoip:PRIVATE",
            "geoip:in-cn@ctcc",
            "192.0.2.1",
            "2001:db8::1",
            "192.0.2.0/24",
            "2001:db8::/32",
            "geoip:test-net_2.example",
        ];
        input["routing"]["rules"] = json!([
            {"domain":domains,"outboundTag":"up"},
            {"ip":ips,"network":"tcp","outboundTag":"deny"},
            {"ip":["0.0.0.0/0", "::/0"],"outboundTag":"outside"},
            {"outboundTag":"up"}
        ]);
        let parsed = crate::parse(json!([input]).to_string()).unwrap();
        assert_eq!(
            parsed.nodes[0].tcp_rules,
            [
                TcpRule {
                    matcher: TcpMatch::Domains(domains.map(String::from).into()),
                    action: TcpAction::Portal
                },
                TcpRule {
                    matcher: TcpMatch::Ips(ips.map(String::from).into()),
                    action: TcpAction::BlockHttp
                },
                TcpRule {
                    matcher: TcpMatch::Ips(vec!["0.0.0.0/0".into(), "::/0".into()]),
                    action: TcpAction::DirectIp
                },
            ]
        );
    }

    #[test]
    fn invalid_geo_groups_discard_the_whole_policy() {
        for (field, prefix) in [("domain", "geosite"), ("ip", "geoip")] {
            for name in [
                "",
                "!private",
                "test@@ads",
                "test:file",
                "../test",
                "a..b",
                "-a",
                "a.",
                "test ",
                "tést",
                "test\n",
                &"a".repeat(129),
            ] {
                let mut input = profile();
                input["routing"]["rules"][2] = json!({
                    (field):[format!("{prefix}:other"), format!("{prefix}:{name}")],
                    "outboundTag":"up"
                });
                assert!(rules(&input, false).is_empty(), "{prefix}:{name:?}");
            }
        }
    }

    #[test]
    fn invalid_ip_exceptions_discard_the_whole_policy() {
        assert!(valid_ip("192.0.2.1/32"));
        assert!(valid_ip("2001:db8::1/128"));
        for token in [
            "",
            "ext:file.dat:test",
            "ext-ip:file.dat:test",
            "geosite:test",
            "!192.0.2.1",
            "192.0.2.256",
            "192.0.2.1:80",
            "[::1]",
            "fe80::1%en0",
            "::ffff:192.0.2.1",
            "::ffff:0:0/96",
            "::ffff:192.0.2.0/120",
            "::ffff:c000:201/128",
            "example.test/24",
            "192.0.2.0/33",
            "2001:db8::/129",
            "::/",
            "::/-1",
            "::/+1",
            "::/01",
            "::/1/2",
        ] {
            let mut input = profile();
            input["routing"]["rules"][2] = json!({"ip":["geoip:private",token],"outboundTag":"up"});
            assert!(rules(&input, false).is_empty(), "{token:?}");
        }
    }

    #[test]
    fn unsupported_conditions_never_widen_a_direct_rule_or_remove_the_portal() {
        for (index, key, value) in [
            (0, "Network", json!("tcp")),
            (1, "inboundTag", json!(["api"])),
            (1, "ip", json!(["geoip:private"])),
            (2, "outboundTag", json!("missing")),
            (2, "domains", json!(["other.test"])),
            (2, "domain", json!(["regexp:other.test"])),
            (2, "domain", json!(["ext-domain:file.dat:test"])),
            (2, "domain", json!(["keyword:other"])),
            (2, "ip", json!(["192.0.2.0/24"])),
            (3, "domain", json!([])),
            (3, "domain", json!(["ext:file.dat:all"])),
            (3, "domain", json!(["geosite:other@ads"])),
            (3, "port", json!("80")),
            (4, "ip", json!([])),
            (4, "ip", json!("192.0.2.1")),
            (4, "ip", json!(["192.0.2.1", null])),
        ] {
            let mut input = profile();
            input["routing"]["rules"][index][key] = value;
            let parsed = crate::parse(json!([input]).to_string()).unwrap();
            assert!(parsed.nodes[0].tcp_rules.is_empty(), "{index} {key}");
        }
        let mut unsafe_direct = profile();
        unsafe_direct["outbounds"][1]["settings"]["redirect"] = json!("127.0.0.1:8080");
        assert!(rules(&unsafe_direct, false).is_empty());
        for duplicate in [
            json!([profile(), unsafe_direct]),
            json!([unsafe_direct, profile()]),
        ] {
            let parsed = crate::parse(duplicate.to_string()).unwrap();
            assert_eq!(parsed.nodes.len(), 1);
            assert!(parsed.nodes[0].tcp_rules.is_empty());
        }
    }
}
