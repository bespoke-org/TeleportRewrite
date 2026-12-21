//! Translate only complete TCP policies. Dropping an unsupported exception
//! could make a later direct rule apply to more traffic than intended.
use serde_json::Value;
use std::collections::HashMap;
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
        let matcher = match (rule.get("domain"), rule.get("protocol")) {
            (Some(domains), None) => {
                let domains: Vec<String> = serde_json::from_value(domains.clone()).ok()?;
                if domains.is_empty() || !domains.iter().all(|d| valid_domain(d)) {
                    return None;
                }
                TcpMatch::Domains(domains)
            }
            (None, Some(p)) if p.as_array()?.as_slice() == ["bittorrent"] => TcpMatch::BitTorrent,
            (None, None) if action == TcpAction::Portal && index + 1 == rules.len() => continue,
            _ => return None,
        };
        result.push(TcpRule { matcher, action });
    }
    // A session has one direct outbound, with one resolution strategy.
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

// Do not pass provider-supplied file references, regexps or arbitrary GeoSite assets to the core.
fn valid_domain(domain: &str) -> bool {
    if domain == "geosite:category-ru" {
        return true;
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
    fn unsupported_conditions_never_widen_a_direct_rule_or_remove_the_portal() {
        for (index, key, value) in [
            (0, "Network", json!("tcp")),
            (1, "inboundTag", json!(["api"])),
            (2, "outboundTag", json!("missing")),
            (2, "ip", json!(["192.0.2.0/24"])),
            (3, "domain", json!([])),
            (3, "domain", json!(["ext:file.dat:all"])),
            (3, "domain", json!(["geosite:other"])),
            (3, "port", json!("80")),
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
