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

pub(super) fn snapshot(shared: &Shared, unconfirmed: bool) -> Result<Response, ErrorBody> {
    let (sources, local) = {
        let catalog = shared.catalog.try_lock().map_err(|_| busy())?;
        let settings = shared.settings.try_lock().map_err(|_| busy())?;
        (catalog.routing_sources(), settings.local_rules.clone())
    };
    Ok(crate::ipc::routing_snapshot(sources, local, unconfirmed))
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

    fn save(
        &self,
        edit: RoutingEdit,
    ) -> Result<(Option<String>, Option<routing::Policy>), ErrorBody> {
        let shared = &self.shared;
        // An import can be waiting on disk. Never park the session owner behind it,
        // and never report busy after an edit has already reached disk.
        let mut catalog = shared.catalog.try_lock().map_err(|_| busy())?;
        let mut settings = shared.settings.try_lock().map_err(|_| busy())?;
        let mut warning = None;
        match edit {
            RoutingEdit::Delete(target) => {
                if self.core.as_ref().is_some_and(|core| core.source == target) {
                    return Err(conflict(
                        "Switch destinations or disconnect before deleting the active portal",
                    ));
                }
                shared.delete(&mut catalog, &mut settings, target)?;
            }
            RoutingEdit::Source(source) => {
                catalog.set_routing_source(
                    source.as_ref(),
                    &shared.config.subscriptions_path(),
                    &shared.geo,
                )?;
            }
            RoutingEdit::Refresh { id, url, parsed } => {
                (_, warning) = catalog.refresh(
                    &id,
                    &url,
                    settings.selected_node.as_ref(),
                    *parsed,
                    &shared.config.subscriptions_path(),
                )?;
            }
            RoutingEdit::Add(rule) => {
                shared.update_settings(&mut settings, |next| {
                    routing::add(&mut next.local_rules, rule, &shared.geo)
                })?;
            }
            RoutingEdit::Remove(rules) => {
                shared.update_settings(&mut settings, |next| {
                    routing::remove(&mut next.local_rules, rules)
                })?;
            }
        }
        let policy = match self.state {
            State::Connected { mode, .. } => Some(routing::Policy::from_saved(
                &catalog,
                &settings,
                mode,
                Some(self.tun.protection.state),
            )),
            _ => None,
        };
        Ok((warning, policy))
    }

    pub(super) async fn edit(
        &mut self,
        edit: RoutingEdit,
        reply: Reply<Response>,
    ) -> Option<Pending> {
        let refresh = match &edit {
            RoutingEdit::Refresh { url, parsed, .. } => Some((url.clone(), parsed.nodes.len())),
            _ => None,
        };
        let (warning, policy) = match self.save(edit) {
            Ok(value) => value,
            Err(error) => {
                let _ = reply.send(Err(error));
                return None;
            }
        };
        if let Some((url, count)) = refresh {
            self.shared
                .report_refresh(&url, count, warning.as_deref())
                .await;
        }
        let (Some(core), Some(policy)) = (&mut self.core, policy) else {
            let _ = reply.send(Ok(Response::Ok { warning }));
            return None;
        };
        let rules = policy.compile();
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
