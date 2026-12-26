use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use tp_contract::error::{bad_request, conflict, internal, not_found, ErrorBody};
use tp_contract::model::{LocalKind, LocalRule};
use tp_xray::GeoData;

fn normalize(kind: LocalKind, target: &str) -> Result<String, ErrorBody> {
    let target = target.trim();
    match kind {
        LocalKind::Exact | LocalKind::Subdomains => super::normalize(target),
        LocalKind::Geosite if tp_subs::valid_geosite(target) => Ok(target.to_ascii_lowercase()),
        LocalKind::Geoip if tp_subs::valid_geoip(target) => Ok(target.to_ascii_lowercase()),
        LocalKind::Geosite | LocalKind::Geoip => Err(bad_request(
            "Use a group name from the installed list, without a prefix",
        )),
        LocalKind::Ip => match tp_subs::parse_ip_target(target) {
            Some((ip, None)) => Ok(ip.to_string()),
            _ => Err(bad_request("Enter a single IPv4 or IPv6 address")),
        },
        LocalKind::Cidr => {
            let Some((ip, Some(prefix))) = tp_subs::parse_ip_target(target) else {
                return Err(bad_request(
                    "Enter an IPv4 or IPv6 network such as 192.0.2.0/24",
                ));
            };
            // Never silently widen a Direct exception by masking off host bits.
            let aligned = match ip {
                IpAddr::V4(ip) => ip.to_bits().trailing_zeros() >= 32 - u32::from(prefix),
                IpAddr::V6(ip) => ip.to_bits().trailing_zeros() >= 128 - u32::from(prefix),
            };
            if !aligned {
                return Err(bad_request(
                    "Use the network address at the start of the CIDR range",
                ));
            }
            Ok(format!("{ip}/{prefix}"))
        }
    }
}

// Single-host networks and individual addresses describe the same exception.
fn key(rule: &LocalRule) -> (LocalKind, &str) {
    if rule.kind == LocalKind::Cidr {
        if let Some((ip, prefix)) = rule.target.split_once('/') {
            if prefix == "128" || (prefix == "32" && !ip.contains(':')) {
                return (LocalKind::Ip, ip);
            }
        }
    }
    (rule.kind, &rule.target)
}

// Leave room in GetRouting for provider sources and the IPC envelope.
fn validate_size(rules: &[LocalRule]) -> Result<(), ErrorBody> {
    if rules.len() > 4096 {
        return Err(bad_request("At most 4096 local rules are allowed"));
    }
    let bytes = serde_json::to_vec(rules)
        .map_err(|err| internal(format!("Failed to serialize local rules: {err}")))?;
    if bytes.len() > 512 * 1024 {
        return Err(bad_request("Local rules exceed 512 KiB"));
    }
    Ok(())
}

pub(crate) fn validate_saved(rules: &[LocalRule]) -> Result<(), ErrorBody> {
    validate_size(rules)?;
    let mut seen = HashSet::new();
    for rule in rules {
        if normalize(rule.kind, &rule.target)? != rule.target || !seen.insert(key(rule)) {
            return Err(bad_request("Invalid or duplicate local rule in settings"));
        }
    }
    Ok(())
}

pub(super) fn validate_local_groups(rules: &[LocalRule], geo: &GeoData) -> Result<(), ErrorBody> {
    for rule in rules {
        let missing = match rule.kind {
            LocalKind::Geosite if !geo.has_site(&rule.target) => "GeoSite",
            LocalKind::Geoip if !geo.has_ip(&rule.target) => "GeoIP",
            _ => continue,
        };
        return Err(bad_request(format!("{missing} group {} is unavailable. Remove this local rule in Settings → Routing.", rule.target))
            .with_detail(serde_json::json!({"reason":"missing_local_group", "kind":rule.kind, "target":rule.target})));
    }
    Ok(())
}

pub(crate) fn remove(
    rules: &mut Vec<LocalRule>,
    mut selection: Vec<LocalRule>,
) -> Result<(), ErrorBody> {
    if selection.is_empty() {
        return Err(bad_request("Select at least one local rule to remove"));
    }
    validate_size(&selection)?;
    // Groups that disappeared after an update must still be removable.
    for rule in &mut selection {
        rule.target = normalize(rule.kind, &rule.target)?;
    }
    let selected: HashMap<_, _> = selection.iter().map(|r| (key(r), r)).collect();
    if selected.len() != selection.len() {
        return Err(bad_request("Duplicate local rule in selection"));
    }
    // Saved keys are unique. Match the entire row, including its route, before deleting any.
    let matches = rules
        .iter()
        .filter(|r| selected.get(&key(r)) == Some(r))
        .count();
    if matches != selection.len() {
        return Err(not_found("Local rule not found"));
    }
    rules.retain(|rule| !selected.contains_key(&key(rule)));
    Ok(())
}

pub(crate) fn add(
    rules: &mut Vec<LocalRule>,
    mut rule: LocalRule,
    geo: &GeoData,
) -> Result<(), ErrorBody> {
    rule.target = normalize(rule.kind, &rule.target)?;
    if rules.iter().any(|r| key(r) == key(&rule)) {
        return Err(conflict(
            "A local rule already exists for this target and match type",
        ));
    }
    validate_local_groups(std::slice::from_ref(&rule), geo)?;
    rules.push(rule);
    if let Err(err) = validate_size(rules) {
        rules.pop();
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tp_contract::model::{LocalKind::*, Route};

    #[test]
    fn absent_local_group_identifies_the_exact_rule_to_remove() {
        let rules = [LocalRule {
            kind: Geosite,
            target: "old-list".into(),
            route: Route::Block,
        }];
        validate_saved(&rules).unwrap();
        let err = validate_local_groups(&rules, &GeoData::default()).unwrap_err();
        assert_eq!(
            err.detail.unwrap(),
            serde_json::json!({
                "reason":"missing_local_group","kind":"geosite","target":"old-list"
            })
        );
    }

    #[test]
    fn canonicalizes_without_expanding_an_exception() {
        for (kind, input, target) in [
            (Geosite, " Geolocation-!CN ", "geolocation-!cn"),
            (Geoip, "IN-CN@CTCC", "in-cn@ctcc"),
            (Ip, "2001:DB8::0001", "2001:db8::1"),
            (Cidr, "2001:DB8:0::/32", "2001:db8::/32"),
            (Cidr, "192.0.2.128/25", "192.0.2.128/25"),
            (Cidr, "0.0.0.0/0", "0.0.0.0/0"),
            (Cidr, "::/0", "::/0"),
        ] {
            assert_eq!(normalize(kind, input).unwrap(), target);
        }
        for (kind, input) in [
            (Geosite, "abc@ads"),
            (Geoip, "!ru"),
            (Geoip, "geoip:ru"),
            (Ip, "127.1"),
            (Ip, "::ffff:192.0.2.1"),
            (Ip, "192.0.2.1/32"),
            (Cidr, "192.0.2.1"),
            (Cidr, "192.0.2.1/24"),
            (Cidr, "10.0.0.0/0"),
            (Cidr, "0.0.0.0/01"),
            (Cidr, "2001:db8::1/32"),
            (Cidr, "::/129"),
            (Cidr, "192.0.2.0/33"),
        ] {
            assert!(normalize(kind, input).is_err(), "{input}");
        }
    }

    #[test]
    fn a_single_ip_conflicts_with_its_host_network_but_not_a_broader_range() {
        for (ip, host, subnet) in [
            ("192.0.2.1", "192.0.2.1/32", "192.0.2.0/24"),
            ("2001:DB8::1", "2001:db8::1/128", "2001:db8::/32"),
        ] {
            let row = |kind, target: &str| LocalRule {
                kind,
                target: target.into(),
                route: Route::Direct,
            };
            let geo = GeoData::default();
            let mut list = Vec::new();
            add(&mut list, row(Ip, ip), &geo).unwrap();
            add(&mut list, row(Cidr, subnet), &geo).unwrap();
            let err = add(&mut list, row(Cidr, host), &geo).unwrap_err();
            assert_eq!(err.code, tp_contract::error::ErrorCode::Conflict);
            assert_eq!(list.len(), 2);
            validate_saved(&list).unwrap();
            remove(&mut list, vec![row(Ip, ip)]).unwrap();
            add(&mut list, row(Cidr, host), &geo).unwrap();
            assert!(add(&mut list, row(Ip, ip), &geo).is_err());
        }
    }
}
