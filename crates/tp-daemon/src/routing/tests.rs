use super::{
    add, compile::compile, depends_on_ip, normalize, predict::predict, remove, route,
    validate_saved,
};
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{
    LocalKind, LocalRule, Route, RouteDecision, RuleOrigin, TcpAction, TcpMatch, TcpRule,
};
use tp_xray::GeoData;

fn check(
    domain: &str,
    local: &[LocalRule],
    provider: &[TcpRule],
    protected: bool,
    geo: &GeoData,
) -> Result<RouteDecision, ErrorBody> {
    Ok(predict(
        &normalize(domain)?,
        local,
        provider,
        protected,
        geo,
        true,
    ))
}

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
fn predictions_and_compilation_agree_when_protection_differs_from_settings() {
    use tp_contract::model::{KillSwitch, RunMode};
    let catalog = crate::Catalog::default();
    let geo = GeoData::default();
    for (mode, saved, active, protected) in [
        (RunMode::Tun, true, None, true),
        (RunMode::Tun, false, None, false),
        (RunMode::Tun, false, Some(KillSwitch::Armed), true),
        (RunMode::Tun, false, Some(KillSwitch::Unknown), true),
        (RunMode::Tun, true, Some(KillSwitch::Off), false),
        (RunMode::Proxy, true, None, false),
        (RunMode::Proxy, true, Some(KillSwitch::Enabled), false),
    ] {
        let settings = tp_settings::Settings {
            kill_switch: saved,
            local_rules: vec![local("a.test", false, Route::Direct)],
            ..Default::default()
        };
        let policy = super::Policy::from_saved(&catalog, &settings, mode, active);
        let decision = policy.predict("a.test", &geo);
        assert_eq!(decision.protected, protected);
        let expected = if protected {
            Route::SelectedProxy
        } else {
            Route::Direct
        };
        assert_eq!(decision.route, Some(expected));
        assert_eq!(route(policy.compile()[0].action), expected);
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
    let geo = GeoData::default();
    for row in &local[..8] {
        let prediction = check(
            "other.test",
            std::slice::from_ref(row),
            std::slice::from_ref(&base),
            false,
            &geo,
        )
        .unwrap();
        let same = row.route == Route::Direct;
        let ip = matches!(row.kind, Ip | Cidr | Geoip);
        assert_eq!(
            prediction.origin,
            if ip && !same {
                RuleOrigin::DependsOnIp
            } else {
                RuleOrigin::Unknown
            }
        );
        assert_eq!(prediction.route, same.then_some(Route::Direct));
        assert_eq!(prediction.matched, None);
    }
    let explicit = check("a.local.test", &local, &[base], false, &geo).unwrap();
    assert_eq!(explicit.route, Some(Route::Block));
    assert_eq!(explicit.overrides, Some(Route::Direct));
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
fn canonical_domain_and_scope_are_unique_but_removal_also_requires_the_route() {
    let mut rules = vec![];
    let exact = local("Bücher.test.", false, Route::Direct);
    let suffix = local("xn--bcher-kva.test", true, Route::Block);
    let stale = local("xn--bcher-kva.test", false, Route::Block);
    add(&mut rules, exact.clone(), &GeoData::default()).unwrap();
    add(&mut rules, suffix.clone(), &GeoData::default()).unwrap();
    assert_eq!(rules[0].target, suffix.target);
    validate_saved(&rules).unwrap();
    assert_eq!(
        add(&mut rules, stale.clone(), &GeoData::default())
            .unwrap_err()
            .code,
        ErrorCode::Conflict
    );
    assert_eq!(
        remove(&mut rules, vec![stale]).unwrap_err().code,
        ErrorCode::NotFound
    );
    remove(&mut rules, vec![exact.clone()]).unwrap();
    assert_eq!(rules, std::slice::from_ref(&suffix));
    assert!(validate_saved(&[exact]).is_err());
    assert!(validate_saved(&[suffix.clone(), suffix]).is_err());
}

#[test]
fn removal_validates_the_whole_selection_before_changing_rule_order() {
    let row = |target| local(target, false, Route::Block);
    let original = vec![row("a.test"), row("b.test"), row("c.test"), row("d.test")];
    let mut rules = original.clone();
    for (selection, expected) in [
        (vec![], ErrorCode::InvalidRequest),
        (
            vec![row("a.test"), row("A.TEST.")],
            ErrorCode::InvalidRequest,
        ),
        (
            vec![row("a.test"), row("*.test")],
            ErrorCode::InvalidRequest,
        ),
        (
            vec![row("a.test"), row("missing.test")],
            ErrorCode::NotFound,
        ),
        (
            vec![row("a.test"), local("b.test", false, Route::Direct)],
            ErrorCode::NotFound,
        ),
    ] {
        assert_eq!(remove(&mut rules, selection).unwrap_err().code, expected);
        assert_eq!(rules, original);
    }
    remove(&mut rules, vec![row(" C.Test. "), row("a.test")]).unwrap();
    assert_eq!(rules, [row("b.test"), row("d.test")]);
}

#[test]
fn add_and_remove_enforce_both_list_limits() {
    for suffix in [
        "test".to_string(),
        format!("{}.{}.test", "a".repeat(60), "b".repeat(60)),
    ] {
        let row = |n| local(&format!("n{n:04}.{suffix}"), false, Route::Block);
        // Each row has the same byte length. Count commas and the final bracket.
        let row_bytes = serde_json::to_vec(&row(0)).unwrap().len() + 1;
        let limit = 4096.min((512 * 1024 - 1) / row_bytes);
        let mut rules: Vec<_> = (0..limit).map(row).collect();
        validate_saved(&rules).unwrap();
        assert_eq!(
            add(&mut rules, row(limit), &GeoData::default())
                .unwrap_err()
                .code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(rules.len(), limit);
        let mut oversized = rules.clone();
        oversized.push(row(limit));
        assert!(validate_saved(&oversized).is_err());
        assert_eq!(
            remove(&mut rules, oversized).unwrap_err().code,
            ErrorCode::InvalidRequest
        );
        assert_eq!(rules.len(), limit);
        let all = rules.clone();
        remove(&mut rules, all).unwrap();
        assert!(rules.is_empty());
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
    let exact = check(
        "A.Example.Test.",
        &rules,
        &provider,
        true,
        &GeoData::default(),
    )
    .unwrap();
    assert_eq!(exact.route, Some(Route::SelectedProxy));
    assert_eq!(exact.overrides, Some(Route::Direct));
    assert!(!exact.protected);
    let suffix = check(
        "x.a.example.test",
        &rules,
        &provider,
        true,
        &GeoData::default(),
    )
    .unwrap();
    assert_eq!(
        suffix,
        RouteDecision {
            source: None,
            origin: RuleOrigin::Local,
            matched: Some("a.example.test".into()),
            route: Some(Route::SelectedProxy),
            overrides: Some(Route::Direct),
            protected: true,
        }
    );
    let off = check("x.a.example.test", &rules, &[], false, &GeoData::default()).unwrap();
    assert_eq!(off.route, Some(Route::Direct));
    assert_eq!(off.overrides, None);
    assert_eq!(
        check("notexample.test", &rules, &[], false, &GeoData::default())
            .unwrap()
            .origin,
        RuleOrigin::Default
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
        let decision = check("x.b.test", &rules, &provider, true, &GeoData::default()).unwrap();
        assert_eq!(decision.origin, RuleOrigin::Provider);
        assert_eq!(decision.route, Some(Route::SelectedProxy));
        assert!(decision.protected);
    }
}

#[test]
fn provider_match_is_first_hit_not_most_specific() {
    let provider = [
        tcp(&["full:one.test", "domain:Two.test"], TcpAction::BlockHttp),
        tcp(&["ONE", "two"], TcpAction::Direct),
        tcp(&["full:notone.test"], TcpAction::Portal),
    ];
    for (domain, expected, matched) in [
        ("ONE.test", Route::Block, "one.test"),
        ("two.test", Route::Block, "Two.test"),
        ("x.two.test", Route::Block, "Two.test"),
        ("x.one.test", Route::Direct, "ONE"),
        ("notone.test", Route::Direct, "ONE"),
        ("nottwo.test", Route::Direct, "two"),
    ] {
        let d = check(domain, &[], &provider, false, &GeoData::default()).unwrap();
        assert_eq!(d.route, Some(expected));
        assert_eq!(d.matched.as_deref(), Some(matched));
    }
    let fallback = check("else.test", &[], &provider, true, &GeoData::default()).unwrap();
    assert_eq!(fallback.route, Some(Route::SelectedProxy));
    assert_eq!(fallback.origin, RuleOrigin::Default);
    assert!(!fallback.protected);
}

#[test]
fn https_skips_bittorrent_and_only_reports_ip_when_the_route_can_change() {
    let geo = GeoData::default();
    let name = "example.test";
    let torrent = TcpRule {
        matcher: TcpMatch::BitTorrent,
        action: TcpAction::BlockHttp,
    };
    let ip = TcpRule {
        matcher: TcpMatch::Ips(vec!["geoip:private".into()]),
        action: TcpAction::Direct,
    };
    let block = tcp(&["full:example.test"], TcpAction::Block);
    let direct = tcp(&["domain:test"], TcpAction::Direct);
    let result = check(name, &[], &[torrent, direct.clone()], false, &geo).unwrap();
    assert_eq!(result.route, Some(Route::Direct));
    assert_eq!(result.origin, RuleOrigin::Provider);
    let protected = check(name, &[], std::slice::from_ref(&ip), true, &geo).unwrap();
    assert_eq!(protected.route, Some(Route::SelectedProxy));
    assert_eq!(protected.matched, None);
    assert!(depends_on_ip(
        name,
        &[ip.clone(), block.clone()],
        Route::Block,
        &geo
    ));
    assert!(!depends_on_ip(
        name,
        &[block, ip.clone()],
        Route::Block,
        &geo
    ));
    assert!(!depends_on_ip(name, &[ip, direct], Route::Direct, &geo));
}

#[test]
fn only_an_earlier_unresolved_rule_prevents_a_definite_answer() {
    let known = tcp(&["full:example.test"], TcpAction::Block);
    for uncertain in [
        TcpRule {
            matcher: TcpMatch::Ips(vec!["geoip:private".into()]),
            action: TcpAction::Direct,
        },
        tcp(
            &["geosite:category-ru", "full:other.test"],
            TcpAction::Direct,
        ),
    ] {
        let origin = if matches!(uncertain.matcher, TcpMatch::Ips(_)) {
            RuleOrigin::DependsOnIp
        } else {
            RuleOrigin::Unknown
        };
        let mut provider = [uncertain, known.clone()];
        let unknown = check("example.test", &[], &provider, true, &GeoData::default()).unwrap();
        assert_eq!(unknown.origin, origin);
        assert_eq!(unknown.route, None);
        assert_eq!(unknown.matched, None);
        assert!(!unknown.protected);
        let local = [local("example.test", true, Route::Direct)];
        let definite = check(
            "example.test",
            &local,
            &provider,
            false,
            &GeoData::default(),
        )
        .unwrap();
        assert_eq!(definite.route, Some(Route::Direct));
        assert_eq!(definite.overrides, None);
        provider.reverse();
        assert_eq!(
            check("example.test", &[], &provider, false, &GeoData::default())
                .unwrap()
                .route,
            Some(Route::Block)
        );
    }
    let mixed = [tcp(
        &["geosite:category-ru", "domain:example.test"],
        TcpAction::Direct,
    )];
    assert_eq!(
        check("example.test", &[], &mixed, false, &GeoData::default())
            .unwrap()
            .route,
        Some(Route::Direct)
    );
}
