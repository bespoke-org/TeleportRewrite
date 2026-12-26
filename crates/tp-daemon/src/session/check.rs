//! Route Check models a new HTTPS connection. Never resolve typed domains.
use super::live::{busy, not_applied, Operation, Pending, Reply};
use super::{Command, Handle, Session};
use crate::routing;
use std::time::Duration;
use tokio::sync::oneshot;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{
    KillSwitch, Route, RouteDecision, RuleOrigin, RunMode, TcpMatch, TcpRule,
};
use tp_state::State;
use tp_xray::XrayClient;

impl Handle {
    pub(crate) async fn live_check(
        &self,
        domain: &str,
        mode: RunMode,
    ) -> Result<RouteDecision, ErrorBody> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Check(routing::normalize(domain)?, mode, tx))
            .await?;
        rx.await.unwrap_or_else(|_| Err(busy()))
    }
}

impl Session {
    pub(super) fn live_check(
        &self,
        domain: String,
        mode: RunMode,
        reply: Reply<RouteDecision>,
    ) -> Option<Pending> {
        let active = self.core.as_ref().filter(
            |_| matches!(self.state, State::Connected { mode: current, .. } if current == mode),
        );
        let tun = mode == RunMode::Tun;
        let query: Operation<Result<RouteDecision, ErrorBody>> = if let Some(core) = active {
            let Some(rules) = core.rules.clone() else {
                let _ = reply.send(Err(not_applied()));
                return None;
            };
            if tun && !core.routing.sees_tls_name() {
                let _ = reply.send(Ok(ip_only(&rules)));
                return None;
            }
            if core.routing.is_group() {
                // TestRoute can advance the balancer. Only the session owner can
                // change a connected policy, and the last replacement is confirmed.
                self.predict(domain, mode, Some(self.tun.protection.state))
            } else {
                let geo = self.shared.geo.clone();
                let socket = core.api_dir.path().join("api");
                let routing = core.routing.clone();
                Box::pin(async move {
                    let inbound = if tun {
                        tp_xrayconf::TUN_TAG
                    } else {
                        tp_xrayconf::SOCKS_TAG
                    };
                    let client = XrayClient::connect(&socket).await?;
                    let tag = client.test_route(inbound, &domain).await?;
                    let route = routing.route_for_tag(&tag);
                    let depends = tun
                        && tokio::task::spawn_blocking(move || {
                            routing::depends_on_ip(&domain, &rules, route, &geo)
                        })
                        .await
                        .map_err(|_| unavailable())?;
                    Ok(decision(route, RuleOrigin::Xray, depends))
                })
            }
        } else {
            self.predict(domain, mode, None)
        };
        Some(Pending::Check(Box::pin(async move {
            let result = tokio::time::timeout(Duration::from_millis(500), query)
                .await
                .unwrap_or_else(|_| Err(unavailable()));
            let _ = reply.send(result);
        })))
    }

    fn predict(
        &self,
        domain: String,
        mode: RunMode,
        active: Option<KillSwitch>,
    ) -> Operation<Result<RouteDecision, ErrorBody>> {
        let shared = self.shared.clone();
        Box::pin(async move {
            // The owner stops polling this query while accepting a switch.
            // A queued lock here could strand the switch behind its own query.
            let policy = {
                let catalog = shared.catalog.try_lock().map_err(|_| busy())?;
                let settings = shared.settings.try_lock().map_err(|_| busy())?;
                routing::Policy::from_saved(&catalog, &settings, mode, active)
            };
            let geo = shared.geo.clone();
            tokio::task::spawn_blocking(move || policy.predict(&domain, &geo))
                .await
                .map_err(|_| unavailable())
        })
    }
}

fn unavailable() -> ErrorBody {
    ErrorBody::new(
        ErrorCode::DatapathUnavailable,
        "Could not check the active routing rules.",
    )
}

pub(super) fn ip_only(rules: &[TcpRule]) -> RouteDecision {
    let depends = rules.iter().any(|r| {
        matches!(r.matcher, TcpMatch::Ips(_)) && routing::route(r.action) != Route::SelectedProxy
    });
    decision(Route::SelectedProxy, RuleOrigin::Default, depends)
}

fn decision(route: Route, origin: RuleOrigin, depends: bool) -> RouteDecision {
    RouteDecision {
        route: (!depends).then_some(route),
        origin: if depends {
            RuleOrigin::DependsOnIp
        } else {
            origin
        },
        matched: None,
        source: None,
        overrides: None,
        protected: false,
    }
}
