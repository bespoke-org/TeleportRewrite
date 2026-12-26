use super::*;
use tp_contract::model::{
    LocalKind, LocalRule, ProviderRule, ProviderSource, Route, RouteDecision, RoutingSource,
    RuleKind, RuleOrigin, RunMode, SubscriptionId,
};

fn source() -> RoutingSource {
    RoutingSource {
        id: SubscriptionId::new("s1"),
        fetched_at_ms: 1800000000000,
        policy: 2,
    }
}

fn local() -> LocalRule {
    LocalRule {
        kind: LocalKind::Subdomains,
        target: "example.invalid".into(),
        route: Route::SelectedProxy,
    }
}

async fn assert_mutation(fixture: &TestDaemon, args: &str, cap: Capability, request: Request) {
    let command = format!("routing {args}");
    let cli = fixture.cli(&command.split_whitespace().collect::<Vec<_>>());
    let daemon = async {
        let mut conn = fixture.handshake(vec![cap]).await;
        reply(&mut conn, request, Response::Ok { warning: None }).await;
        assert!(conn.next_frame().await.is_err());
    };
    let (result, ()) = tokio::join!(execute(cli), daemon);
    result.unwrap();
}

#[tokio::test]
async fn mutations_send_exactly_the_reviewed_source_or_full_local_row() {
    let fixture = TestDaemon::new("routing-write").await;
    for (args, cap, request) in [
        (
            "approve --id s1 --revision 1800000000000 --policy 2",
            Capability::SetRoutingSource,
            Request::SetRoutingSource {
                source: Some(source()),
            },
        ),
        (
            "off",
            Capability::SetRoutingSource,
            Request::SetRoutingSource { source: None },
        ),
        (
            "add example.invalid --route selected-proxy --include-subdomains",
            Capability::AddLocalRule,
            Request::AddLocalRule { rule: local() },
        ),
        (
            "remove example.invalid --route selected-proxy --include-subdomains",
            Capability::RemoveLocalRules,
            Request::RemoveLocalRules {
                rules: vec![local()],
            },
        ),
    ] {
        assert_mutation(&fixture, args, cap, request).await;
    }
}

#[tokio::test]
async fn local_kinds_add_and_remove_without_looking_up_groups_or_providers() {
    let fixture = TestDaemon::new("routing-kinds").await;
    for (flag, target, kind) in [
        ("", "example.invalid", LocalKind::Exact),
        ("--kind exact", "example.invalid", LocalKind::Exact),
        (
            "--kind subdomains",
            "example.invalid",
            LocalKind::Subdomains,
        ),
        ("--kind geosite", "category-test", LocalKind::Geosite),
        ("--kind geoip", "private", LocalKind::Geoip),
        ("--kind ip", "192.0.2.1", LocalKind::Ip),
        ("--kind ip", "2001:db8::1", LocalKind::Ip),
        ("--kind cidr", "192.0.2.0/24", LocalKind::Cidr),
        ("--kind cidr", "2001:db8::/32", LocalKind::Cidr),
    ] {
        let rule = LocalRule {
            kind,
            target: target.into(),
            route: Route::Block,
        };
        for (verb, cap, request) in [
            (
                "add",
                Capability::AddLocalRule,
                Request::AddLocalRule { rule: rule.clone() },
            ),
            (
                "remove",
                Capability::RemoveLocalRules,
                Request::RemoveLocalRules { rules: vec![rule] },
            ),
        ] {
            let args = format!("{verb} {flag} {target} --route block");
            assert_mutation(&fixture, &args, cap, request).await;
        }
    }
}

#[tokio::test]
async fn preview_reads_all_rows_in_order_and_warns_about_direct_on_the_last_page() {
    let fixture = TestDaemon::new("routing-preview").await;
    let daemon = async {
        let mut conn = fixture.handshake(vec![Capability::ListProviderRules]).await;
        let first = (0..1000)
            .map(|i| ProviderRule {
                target: format!("host-{i}.invalid"),
                route: Route::Block,
                kind: RuleKind::Exact,
            })
            .collect();
        let last = vec![ProviderRule {
            target: "example.invalid".into(),
            route: Route::Direct,
            kind: RuleKind::Subdomains,
        }];
        for (offset, rules) in [(0, first), (1000, last)] {
            reply(
                &mut conn,
                Request::ListProviderRules {
                    source: source(),
                    offset,
                },
                Response::ProviderRules { rules, total: 1001 },
            )
            .await;
        }
        assert!(conn.next_frame().await.is_err());
    };
    let read = async {
        let client = ipc::Handshake::Standard(&[])
            .connect(Some(fixture.server.path()))
            .await
            .unwrap();
        let preview = crate::routing::preview(&client, source()).await.unwrap();
        let text = preview.to_string();
        assert!(text.contains("1001. Direct · Domain and subdomains · example.invalid"));
        assert!(text.contains("expose your IP") && text.contains("kill switch"));
        assert!(text.contains("immediately") && text.contains("Existing connections"));
        let json = serde_json::to_value(preview).unwrap();
        assert_eq!(json["source"], serde_json::json!(source()));
        assert_eq!(json["rules"][999]["target"], "host-999.invalid");
        assert_eq!(json["rules"][1000]["route"], "direct");
        assert!(json["warning"].is_string());
    };
    tokio::join!(read, daemon);
}

#[tokio::test]
async fn preview_rejects_a_stalled_page_instead_of_showing_partial_rules() {
    let fixture = TestDaemon::new("routing-incomplete").await;
    let cli = fixture.cli(&[
        "routing",
        "preview",
        "--id",
        "s1",
        "--revision",
        "1800000000000",
        "--policy",
        "2",
    ]);
    let daemon = async {
        let mut conn = fixture.handshake(vec![Capability::ListProviderRules]).await;
        reply(
            &mut conn,
            Request::ListProviderRules {
                source: source(),
                offset: 0,
            },
            Response::ProviderRules {
                rules: vec![],
                total: 1,
            },
        )
        .await;
        assert!(conn.next_frame().await.is_err());
    };
    let (result, ()) = tokio::join!(execute(cli), daemon);
    assert_eq!(result.unwrap_err().code, ErrorCode::Internal);
}

#[tokio::test]
async fn routing_get_only_requests_summary_labels_when_supported() {
    let fixture = TestDaemon::new("routing-labels").await;
    for labels in [true, false] {
        let daemon = async {
            let mut caps = vec![Capability::GetRouting];
            if labels {
                caps.push(Capability::Subscriptions);
            }
            let mut conn = fixture.handshake(caps).await;
            reply(
                &mut conn,
                Request::GetRouting,
                Response::Routing {
                    sources: vec![ProviderSource {
                        source: source(),
                        portal: Some("Berlin".into()),
                        selected: true,
                    }],
                    local_rules: vec![local()],
                    sources_omitted: false,
                    unconfirmed: false,
                },
            )
            .await;
            if labels {
                let sub = serde_json::from_value(serde_json::json!({
                    "id": "s1", "url": "https://example.invalid/private", "node_count": 2,
                    "profile_title": "Personal"
                }))
                .unwrap();
                reply(
                    &mut conn,
                    Request::ListSubscriptions { summary: true },
                    Response::Subscriptions {
                        subscriptions: vec![sub],
                    },
                )
                .await;
            }
            assert!(conn.next_frame().await.is_err());
        };
        let (result, ()) = tokio::join!(execute(fixture.cli(&["routing", "get"])), daemon);
        result.unwrap();
    }
}

#[tokio::test]
async fn unconfirmed_routing_still_shows_saved_rules_without_another_request() {
    let fixture = TestDaemon::new("routing-unconfirmed").await;
    for json in [true, false] {
        let mut cli = fixture.cli(&["routing", "get"]);
        cli.options.json = json;
        let daemon = async {
            let mut conn = fixture.handshake(vec![Capability::GetRouting]).await;
            reply(
                &mut conn,
                Request::GetRouting,
                Response::Routing {
                    sources: vec![],
                    local_rules: vec![local()],
                    sources_omitted: false,
                    unconfirmed: true,
                },
            )
            .await;
            assert!(conn.next_frame().await.is_err());
        };
        let (result, ()) = tokio::join!(execute(cli), daemon);
        assert_eq!(result.unwrap(), 0);
    }
}

#[test]
fn check_distinguishes_live_routes_ip_uncertainty_and_ambiguous_matches() {
    let mut decision = RouteDecision {
        origin: RuleOrigin::Xray,
        route: Some(Route::Direct),
        matched: None,
        overrides: None,
        protected: false,
        source: None,
    };
    let live = crate::routing::decision_text(&decision, RunMode::Proxy);
    for label in [
        "local proxy",
        "HTTPS over TCP/443",
        "no DNS",
        "Direct",
        "Active Xray",
    ] {
        assert!(live.contains(label), "{live}");
    }
    decision.origin = RuleOrigin::Unknown;
    let ambiguous = crate::routing::decision_text(&decision, RunMode::Tun);
    assert!(ambiguous.contains("Direct") && ambiguous.contains("Multiple possible matches"));
    decision.route = None;
    assert!(crate::routing::decision_text(&decision, RunMode::Tun).contains("Unknown"));
    decision.origin = RuleOrigin::DependsOnIp;
    let uncertain = crate::routing::decision_text(&decision, RunMode::Tun);
    assert!(uncertain.contains("VPN") && uncertain.contains("Depends on IP"));
    assert!(!uncertain.contains("Unknown"));
}

#[test]
fn routing_errors_keep_only_the_safe_message_and_reason() {
    for (code, reason, hint) in [
        (
            ErrorCode::DatapathUnavailable,
            "routing_not_applied",
            "Reconnect",
        ),
        (ErrorCode::Conflict, "routing_busy", "Try again"),
    ] {
        let mut error = ErrorBody::new(code, "private").with_detail(serde_json::json!({
            "reason": reason, "diagnostic": "private"
        }));
        sanitize_error(&mut error);
        assert_eq!(error.code, code);
        assert_eq!(error.detail, Some(serde_json::json!({"reason": reason})));
        assert!(error.message.contains(hint));
        assert_eq!(
            error.message.contains("saved"),
            reason == "routing_not_applied"
        );
        assert!(!error.message.contains("private"));
    }
}

#[tokio::test]
async fn check_uses_the_requested_mode_without_looking_up_current_status() {
    let fixture = TestDaemon::new("routing-check").await;
    for mode in [RunMode::Tun, RunMode::Proxy] {
        let mut args = vec!["routing", "check", "example.invalid"];
        if mode == RunMode::Proxy {
            args.push("--proxy");
        }
        let daemon = async {
            let mut conn = fixture.handshake(vec![Capability::CheckDomain]).await;
            let protected = mode == RunMode::Tun;
            let decision = RouteDecision {
                source: None,
                route: Some(if protected {
                    Route::SelectedProxy
                } else {
                    Route::Direct
                }),
                origin: RuleOrigin::Local,
                matched: Some("example.invalid".into()),
                overrides: Some(Route::Block),
                protected,
            };
            reply(
                &mut conn,
                Request::CheckDomain {
                    domain: "example.invalid".into(),
                    mode,
                },
                Response::DomainCheck { decision },
            )
            .await;
        };
        let (result, ()) = tokio::join!(execute(fixture.cli(&args)), daemon);
        result.unwrap();
    }
}
