//! Predict HTTPS routing from a normalized hostname, without DNS.
use super::{compile::local_rules, route, target};
use tp_contract::model::{
    LocalRule, Route, RouteDecision, RuleKind, RuleOrigin, TcpAction, TcpMatch, TcpRule,
};
use tp_xray::GeoData;

fn matches(domain: &str, name: &str) -> bool {
    domain == name
        || domain
            .strip_suffix(name)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

// Keep only the possible effective actions of unresolved rules before the first
// definite name match. A known hit in the same batch resolves all its alternatives.
#[derive(Default)]
struct Candidates {
    ips: Vec<Route>,
    sites: Vec<Route>,
}

fn decide(
    domain: &str,
    rules: &[TcpRule],
    origin: RuleOrigin,
    geo: &GeoData,
    possible: &mut Candidates,
) -> RouteDecision {
    let mut groups = std::collections::HashMap::new();
    for rule in rules {
        let action = route(rule.action);
        let names = match &rule.matcher {
            TcpMatch::Domains(names) => names,
            TcpMatch::Ips(_) => {
                if !possible.ips.contains(&action) {
                    possible.ips.push(action);
                }
                continue;
            }
            // The input models HTTPS over TCP, never a BitTorrent flow.
            TcpMatch::BitTorrent => continue,
        };
        let mut uncertain = false;
        for raw in names {
            let (kind, name) = target(raw);
            let hit = match kind {
                RuleKind::Exact => domain.eq_ignore_ascii_case(name),
                RuleKind::Subdomains => matches(domain, &name.to_ascii_lowercase()),
                RuleKind::Contains => domain.contains(&name.to_ascii_lowercase()),
                RuleKind::Geosite => {
                    match *groups
                        .entry(name.to_ascii_lowercase())
                        .or_insert_with(|| geo.site_matches(name, domain))
                    {
                        Some(hit) => hit,
                        None => {
                            uncertain = true;
                            continue;
                        }
                    }
                }
                _ => unreachable!("not a domain matcher"),
            };
            if hit {
                let matched = (!uncertain || origin != RuleOrigin::Local)
                    .then(|| if kind == RuleKind::Geosite { raw } else { name }.to_owned());
                return RouteDecision {
                    origin,
                    route: Some(action),
                    matched,
                    source: None,
                    overrides: None,
                    protected: false,
                };
            }
        }
        if uncertain && !possible.sites.contains(&action) {
            possible.sites.push(action);
        }
    }
    RouteDecision {
        origin: RuleOrigin::Default,
        route: Some(Route::SelectedProxy),
        source: None,
        matched: None,
        overrides: None,
        protected: false,
    }
}

pub(crate) fn depends_on_ip(domain: &str, rules: &[TcpRule], result: Route, geo: &GeoData) -> bool {
    if !rules
        .iter()
        .any(|r| matches!(r.matcher, TcpMatch::Ips(_)) && route(r.action) != result)
    {
        return false;
    }
    let mut possible = Candidates::default();
    decide(domain, rules, RuleOrigin::Xray, geo, &mut possible);
    possible.ips.iter().any(|&r| r != result)
}

pub(super) fn predict(
    domain: &str,
    local: &[LocalRule],
    provider: &[TcpRule],
    protected: bool,
    geo: &GeoData,
    has_ip: bool,
) -> RouteDecision {
    let mut possible = Candidates::default();
    let mut decision = decide(
        domain,
        &local_rules(local, TcpAction::Direct),
        RuleOrigin::Local,
        geo,
        &mut possible,
    );
    if decision.origin == RuleOrigin::Default {
        decision = decide(domain, provider, RuleOrigin::Provider, geo, &mut possible);
    } else {
        let mut other = Candidates::default();
        let base = decide(domain, provider, RuleOrigin::Provider, geo, &mut other);
        if base.origin == RuleOrigin::Provider
            && (!has_ip || other.ips.is_empty())
            && other.sites.is_empty()
        {
            decision.overrides = base.route;
        }
    }
    if protected && decision.route == Some(Route::Direct) {
        decision.route = Some(Route::SelectedProxy);
        decision.protected = true;
    }
    if !has_ip {
        possible.ips.clear();
    }
    if !possible.ips.is_empty() || !possible.sites.is_empty() {
        let different = |&r: &Route| {
            let effective = if protected && r == Route::Direct {
                Route::SelectedProxy
            } else {
                r
            };
            Some(effective) != decision.route
        };
        let ip = possible.ips.iter().any(different);
        let site = possible.sites.iter().any(different);
        decision.origin = if ip && !site {
            RuleOrigin::DependsOnIp
        } else {
            RuleOrigin::Unknown
        };
        if ip || site {
            decision.route = None;
        }
        decision.matched = None;
        decision.overrides = None;
        decision.protected = false;
    }
    decision
}
