//! Compile local precedence and provider order for both startup and live replacement.
use super::route;
use std::cmp::Reverse;
use tp_contract::model::{LocalKind, LocalRule, Route, TcpAction, TcpMatch, TcpRule};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Priority {
    Exact,
    Subdomains(Reverse<usize>),
    Ip,
    Cidr(Reverse<u8>),
    Geosite,
    Geoip,
}

fn priority(rule: &LocalRule) -> Priority {
    match rule.kind {
        LocalKind::Exact => Priority::Exact,
        LocalKind::Subdomains => Priority::Subdomains(Reverse(rule.target.matches('.').count())),
        LocalKind::Ip => Priority::Ip,
        LocalKind::Cidr => {
            let prefix = rule
                .target
                .split_once('/')
                .and_then(|(_, n)| n.parse().ok())
                .expect("validated local CIDR");
            Priority::Cidr(Reverse(prefix))
        }
        LocalKind::Geosite => Priority::Geosite,
        LocalKind::Geoip => Priority::Geoip,
    }
}

pub(super) fn local_rules(local: &[LocalRule], direct: TcpAction) -> Vec<TcpRule> {
    let mut local: Vec<_> = local.iter().collect();
    // Equal-depth domains and equal-length networks cannot overlap. Sort those by
    // action to share Xray matchers, but preserve insertion order for overlapping groups.
    local.sort_by_cached_key(|r| {
        let rank = match (r.kind, r.route) {
            (LocalKind::Geosite | LocalKind::Geoip, _) | (_, Route::SelectedProxy) => 0,
            (_, Route::Direct) => 1,
            (_, Route::Block) => 2,
        };
        (priority(r), rank)
    });
    let mut rules = Vec::new();
    for batch in local.chunk_by(|a, b| a.route == b.route && priority(a) == priority(b)) {
        let first = batch[0];
        let targets = batch
            .iter()
            .map(|r| match r.kind {
                LocalKind::Exact => format!("full:{}", r.target),
                LocalKind::Subdomains => format!("domain:{}", r.target),
                LocalKind::Geosite => format!("geosite:{}", r.target),
                LocalKind::Geoip => format!("geoip:{}", r.target),
                LocalKind::Ip | LocalKind::Cidr => r.target.clone(),
            })
            .collect();
        let matcher = match first.kind {
            LocalKind::Ip | LocalKind::Cidr | LocalKind::Geoip => TcpMatch::Ips(targets),
            _ => TcpMatch::Domains(targets),
        };
        let action = match first.route {
            Route::SelectedProxy => TcpAction::Portal,
            Route::Direct => direct,
            Route::Block => TcpAction::Block,
        };
        rules.push(TcpRule { matcher, action });
    }
    rules
}

pub(super) fn compile(local: &[LocalRule], provider: &[TcpRule], protected: bool) -> Vec<TcpRule> {
    let direct = if provider
        .iter()
        .any(|rule| rule.action == TcpAction::DirectIp)
    {
        TcpAction::DirectIp
    } else {
        TcpAction::Direct
    };
    let mut rules = local_rules(local, direct);
    rules.extend_from_slice(provider);
    if protected {
        for rule in &mut rules {
            if route(rule.action) == Route::Direct {
                rule.action = TcpAction::Portal;
            }
        }
    }
    rules
}
