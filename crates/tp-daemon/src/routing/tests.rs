use super::{compile::compile, normalize, route, validate_saved};
use tp_contract::error::ErrorCode;
use tp_contract::model::{LocalKind, LocalRule, Route, TcpAction, TcpMatch, TcpRule};

fn local(domain: &str, include_subdomains: bool, route: Route) -> LocalRule {
    LocalRule {
        target: domain.to_owned(),
        kind: if include_subdomains {
            LocalKind::Subdomains
        } else {
            LocalKind::Exact
        },
        route,
    }
}

fn tcp(names: &[&str], action: TcpAction) -> TcpRule {
    TcpRule {
        matcher: TcpMatch::Domains(names.iter().map(|s| s.to_string()).collect()),
        action,
    }
}

#[test]
fn local_geo_and_network_priorities_do_not_depend_on_action() {
    use LocalKind::*;
    let row = |kind, target: &str, route| LocalRule {
        kind,
        target: target.into(),
        route,
    };
    let local = [
        row(Geoip, "private", Route::Block),
        row(Geosite, "first", Route::Direct),
        row(Cidr, "192.0.0.0/16", Route::Direct),
        row(Geosite, "second", Route::SelectedProxy),
        row(Geoip, "other", Route::Direct),
        row(Geosite, "third", Route::Direct),
        row(Cidr, "192.0.2.0/24", Route::Block),
        row(Ip, "192.0.2.1", Route::SelectedProxy),
        row(Subdomains, "local.test", Route::Block),
    ];
    validate_saved(&local).unwrap();
    let base = tcp(&["domain:test"], TcpAction::DirectIp);
    let ips = |target: &str, action| TcpRule {
        matcher: TcpMatch::Ips(vec![target.into()]),
        action,
    };
    let rules = compile(&local, std::slice::from_ref(&base), false);
    assert_eq!(
        rules,
        [
            tcp(&["domain:local.test"], TcpAction::Block),
            ips("192.0.2.1", TcpAction::Portal),
            ips("192.0.2.0/24", TcpAction::Block),
            ips("192.0.0.0/16", TcpAction::DirectIp),
            tcp(&["geosite:first"], TcpAction::DirectIp),
            tcp(&["geosite:second"], TcpAction::Portal),
            tcp(&["geosite:third"], TcpAction::DirectIp),
            ips("geoip:private", TcpAction::Block),
            ips("geoip:other", TcpAction::DirectIp),
            base.clone(),
        ]
    );
    for (normal, protected) in rules
        .iter()
        .zip(compile(&local, std::slice::from_ref(&base), true))
    {
        assert_eq!(normal.matcher, protected.matcher);
        assert_eq!(
            protected.action,
            if normal.action == TcpAction::Block {
                TcpAction::Block
            } else {
                TcpAction::Portal
            }
        );
    }
}

#[test]
fn accepts_only_bare_hosts_and_checks_lengths_after_idna() {
    assert_eq!(normalize(" BÜCHER。Test. ").unwrap(), "xn--bcher-kva.test");
    let longest = [
        "a".repeat(63),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(61),
    ]
    .join(".");
    assert_eq!(normalize(&longest).unwrap(), longest);
    for invalid in [
        "",
        ".",
        ".test",
        "a..test",
        "a.test..",
        "*.test",
        "-a.test",
        "a-.test",
        "a_b.test",
        "two words.test",
        "a%2Etest",
        "a.test:80",
        "user@a.test",
        "https://a.test",
        "a.test/a",
        "a.test?query",
        "a.test#anchor",
        "domain:a.test",
        "192.0.2.1",
        "127.1",
        "0x7f000001",
        "::1",
        "[::1]",
        "xn--.test",
        &format!("{longest}d"),
        &format!("{}.test", "ü".repeat(60)),
    ] {
        assert_eq!(
            normalize(invalid).unwrap_err().code,
            ErrorCode::InvalidRequest,
            "{invalid}"
        );
    }
}

#[test]
fn local_precedence_and_provider_direct_strategy_match_the_compiled_rules() {
    let rules = [
        local("example.test", true, Route::Block),
        local("other.test", true, Route::Block),
        local("a.example.test", true, Route::Direct),
        local("a.example.test", false, Route::SelectedProxy),
    ];
    let provider = [
        tcp(&["domain:test"], TcpAction::DirectIp),
        tcp(&["test"], TcpAction::BlockHttp),
    ];
    assert_eq!(
        compile(&rules, &provider, false),
        [
            tcp(&["full:a.example.test"], TcpAction::Portal),
            tcp(&["domain:a.example.test"], TcpAction::DirectIp),
            tcp(
                &["domain:example.test", "domain:other.test"],
                TcpAction::Block
            ),
            provider[0].clone(),
            provider[1].clone(),
        ]
    );
}

#[test]
fn full_local_list_builds_one_matcher_per_priority_and_action() {
    let local: Vec<_> = (0..4096)
        .map(|i| {
            let route = [Route::Direct, Route::Block, Route::SelectedProxy][i % 3];
            local(&format!("a{i}.test"), i % 2 != 0, route)
        })
        .collect();
    let compiled = compile(&local, &[], false);
    assert_eq!(compiled.len(), 6);
    let mut names = std::collections::HashMap::new();
    for rule in compiled {
        let TcpMatch::Domains(domains) = rule.matcher else {
            panic!()
        };
        for name in domains {
            assert!(names.insert(name, route(rule.action)).is_none());
        }
    }
    for row in local {
        let prefix = if row.kind == LocalKind::Subdomains {
            "domain"
        } else {
            "full"
        };
        assert_eq!(
            names.remove(&format!("{prefix}:{}", row.target)),
            Some(row.route)
        );
    }
    assert!(names.is_empty());
}

#[test]
fn protection_remaps_both_kinds_of_direct_without_mutating_the_provider() {
    let rules = [local("a.test", false, Route::Direct)];
    for action in [TcpAction::Direct, TcpAction::DirectIp] {
        let provider = [tcp(&["domain:b.test"], action)];
        assert!(compile(&rules, &provider, true)
            .iter()
            .all(|r| r.action == TcpAction::Portal));
        assert!(compile(&rules, &provider, false)
            .iter()
            .all(|r| r.action == action));
    }
}
