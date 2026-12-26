//! The session owner serializes saves and whole-policy replacements with switches and teardown.
use super::{Command, Handle, Session};
use crate::{routing, Shared};
use std::{future::Future, pin::Pin};
use tokio::sync::oneshot;
use tp_contract::error::{conflict, internal, ErrorBody, ErrorCode};
use tp_contract::model::{LocalRule, NoticeSeverity, RoutingSource, SubscriptionId, TcpRule};
use tp_contract::protocol::{PortalTarget, Response};
use tp_state::State;

pub(crate) enum RoutingEdit {
    Source(Option<RoutingSource>),
    Delete(PortalTarget),
    Add(LocalRule),
    Remove(Vec<LocalRule>),
    Refresh {
        id: SubscriptionId,
        url: String,
        parsed: Box<tp_subs::Subscription>,
    },
}

pub(super) fn busy() -> ErrorBody {
    conflict("Wait for the connection change to finish, then try again.")
        .with_detail(serde_json::json!({"reason":"routing_busy"}))
}

pub(super) fn not_applied() -> ErrorBody {
    ErrorBody::new(ErrorCode::DatapathUnavailable,
        "Changes saved, but the active rules couldn’t be confirmed. Reconnect to apply saved rules.")
        .with_detail(serde_json::json!({"reason":"routing_not_applied"}))
}

impl Handle {
    pub(crate) async fn routing_snapshot(&self) -> Result<Response, ErrorBody> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Snapshot(tx)).await?;
        rx.await
            .map_err(|_| internal("Session stopped before reading routing"))?
    }

    pub(crate) async fn edit(&self, edit: RoutingEdit) -> Result<Response, ErrorBody> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Edit(edit, tx)).await?;
        rx.await
            .map_err(|_| internal("Session stopped before confirming routing"))?
    }
}

pub(super) async fn snapshot(shared: &Shared, reply: Reply<Response>, unconfirmed: bool) {
    let catalog = shared.catalog.lock().await;
    let sources = catalog.routing_sources();
    let local = shared.settings.lock().await.local_rules.clone();
    drop(catalog);
    let _ = reply.send(Ok(crate::ipc::routing_snapshot(
        sources,
        local,
        unconfirmed,
    )));
}

pub(super) type Reply<T> = oneshot::Sender<Result<T, ErrorBody>>;
pub(super) type Operation<T> = Pin<Box<dyn Future<Output = T> + Send>>;

// The owner polls at most one API call alongside the child, helper and network.
// Dropping an update also kills the transient Xray CLI, never the running core.
pub(super) enum Pending {
    Check(Operation<()>),
    Update {
        reply: Reply<Response>,
        job: Operation<Option<Vec<TcpRule>>>,
        warning: Option<String>,
    },
}

pub(super) fn updating(pending: &Option<Pending>) -> bool {
    matches!(pending, Some(Pending::Update { .. }))
}

pub(super) fn cancel(pending: &mut Option<Pending>) {
    if let Some(Pending::Update { reply, .. }) = pending.take() {
        let _ = reply.send(Err(not_applied()));
    }
}

pub(super) struct Updated {
    reply: Reply<Response>,
    rules: Option<Vec<TcpRule>>,
    warning: Option<String>,
}

pub(super) async fn complete(pending: &mut Option<Pending>) -> Option<Updated> {
    let rules = match pending {
        None => std::future::pending().await,
        Some(Pending::Check(job)) => {
            job.await;
            None
        }
        Some(Pending::Update { job, .. }) => job.await,
    };
    match pending.take() {
        Some(Pending::Update { reply, warning, .. }) => Some(Updated {
            reply,
            rules,
            warning,
        }),
        _ => None,
    }
}

impl Session {
    pub(super) async fn finish_routing(&mut self, update: Option<Updated>) {
        let Some(Updated {
            reply,
            rules,
            warning,
        }) = update
        else {
            return;
        };
        if let (Some(core), Some(rules)) = (&mut self.core, rules) {
            core.rules = Some(rules.into());
            let _ = reply.send(Ok(Response::Ok { warning }));
        } else {
            let error = not_applied();
            self.shared
                .emit_notice(NoticeSeverity::Warning, error.code, &error.message)
                .await;
            let _ = reply.send(Err(error));
        }
    }

    async fn save(&self, edit: RoutingEdit) -> Result<Option<String>, ErrorBody> {
        let shared = &self.shared;
        let mut warning = None;
        match edit {
            RoutingEdit::Delete(target) => {
                if self.core.as_ref().is_some_and(|core| core.source == target) {
                    return Err(conflict(
                        "Switch destinations or disconnect before deleting the active portal",
                    ));
                }
                shared.delete(target).await?;
            }
            RoutingEdit::Source(source) => {
                shared.catalog.lock().await.set_routing_source(
                    source.as_ref(),
                    &shared.config.subscriptions_path(),
                    &shared.geo,
                )?;
            }
            RoutingEdit::Refresh { id, url, parsed } => {
                warning = shared.commit_refresh(id, url, *parsed).await?;
            }
            RoutingEdit::Add(rule) => {
                let mut settings = shared.settings.lock().await;
                shared.update_settings(&mut settings, |next| {
                    routing::add(&mut next.local_rules, rule, &shared.geo)
                })?;
            }
            RoutingEdit::Remove(rules) => {
                let mut settings = shared.settings.lock().await;
                shared.update_settings(&mut settings, |next| {
                    routing::remove(&mut next.local_rules, rules)
                })?;
            }
        }
        Ok(warning)
    }

    pub(super) async fn edit(
        &mut self,
        edit: RoutingEdit,
        reply: Reply<Response>,
    ) -> Option<Pending> {
        let warning = match self.save(edit).await {
            Ok(value) => value,
            Err(error) => {
                let _ = reply.send(Err(error));
                return None;
            }
        };
        let (Some(core), State::Connected { mode, .. }) = (&mut self.core, &self.state) else {
            let _ = reply.send(Ok(Response::Ok { warning }));
            return None;
        };
        let rules = self
            .shared
            .routing_policy(*mode, Some(self.tun.protection.state))
            .await
            .compile();
        if core.rules.as_deref() == Some(rules.as_slice()) {
            let _ = reply.send(Ok(Response::Ok { warning }));
            return None;
        }
        // Never rewrite the startup file as a source of truth. Every startup compiles fresh
        // from the saved policy, even if an earlier RPC was interrupted.
        core.rules = None;

        let routing = core.routing.clone();
        let binary = core.xray_bin.clone();
        let socket = core.api_dir.path().join("api");
        let job = Box::pin(async move {
            let config = routing.replacement(&rules).ok()?;
            tp_xray::replace_rules(&binary, &socket, &config)
                .await
                .ok()?;
            Some(rules)
        });
        Some(Pending::Update {
            reply,
            job,
            warning,
        })
    }
}
