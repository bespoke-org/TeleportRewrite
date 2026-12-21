//! Local client protocol and event delivery.
use crate::subs;
use crate::{
    session::{Handle, Intent},
    Shared,
};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tp_bus::EventStream;
use tp_contract::error::{bad_request, conflict, ErrorBody};
use tp_contract::model::{Capability, ConnectionView, DaemonDiagnostics, DaemonHello, RunMode};
use tp_contract::protocol::{Event, Frame, Outcome, PortalTarget, Request, RequestId, Response};
use tp_ipc::Connection;

const CAPABILITIES: &[Capability] = &[
    Capability::ProxyMode,
    // Session unit tests supply a simulated helper on every platform.
    #[cfg(any(target_os = "macos", test))]
    Capability::TunMode,
    #[cfg(target_os = "macos")]
    Capability::KillSwitch,
    Capability::Stats,
    Capability::Probe,
    Capability::ProbeCache,
    Capability::Subscriptions,
    Capability::NodeImport,
    Capability::SubscriptionFetch,
    Capability::SubscriptionTcpRouting,
    Capability::PortalDeletion,
    Capability::PortalSharing,
];

impl Shared {
    fn hello(&self) -> DaemonHello {
        DaemonHello {
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: tp_contract::PROTOCOL_VERSION,
            capabilities: CAPABILITIES.to_vec(),
            pid: std::process::id(),
            started_at_ms: self.started_at_ms,
            diagnostics: None,
        }
    }
}

async fn diagnose(
    config: &crate::DaemonConfig,
    portal_count: usize,
    helper_socket: Option<&std::path::Path>,
) -> DaemonDiagnostics {
    // Resolve the configured executable without launching it. The helper handshake sends Status only.
    let xray_available = config.resolve_xray_bin().is_ok();
    let helper_available = if let Some(path) = helper_socket {
        let check = crate::helper::HelperClient::connect(path);
        Some(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(2), check).await,
            Ok(Ok(_))
        ))
    } else {
        None
    };
    DaemonDiagnostics {
        portal_count,
        xray_available,
        helper_available,
    }
}

/// Reserve the terminal reply before accepting a change. The session owner must never
/// wait for a client to read its socket, including during rollback.
pub(super) struct Completion {
    id: RequestId,
    permit: mpsc::OwnedPermit<Frame>,
}

impl Completion {
    pub(super) fn finish(self, result: Result<ConnectionView, ErrorBody>) {
        let outcome = match result {
            Ok(view) => Outcome::ok(Response::Status(view)),
            Err(error) => Outcome::error(error),
        };
        self.permit.send(Frame::response(self.id, outcome));
    }
}

/// Handle incoming requests and forward subscribed events on one connection.
/// Prioritize requests in select so a busy event stream cannot starve client responses.
pub(super) async fn handle_connection(shared: Arc<Shared>, session: Handle, mut conn: Connection) {
    let Ok(Frame::Request { id, request }) = conn.next_frame().await else {
        return;
    };
    let hello = match request {
        Request::Hello {
            protocol_version,
            diagnostics,
            ..
        } if protocol_version == tp_contract::PROTOCOL_VERSION => {
            let mut hello = shared.hello();
            if diagnostics {
                // A full catalog can exceed the IPC frame limit. Only send the count.
                let count = shared.catalog.lock().await.unique_nodes().count();
                hello.diagnostics = Some(
                    diagnose(&shared.config, count, shared.diagnostic_helper.as_deref()).await,
                );
            }
            Outcome::ok(Response::Hello(hello))
        }
        Request::Hello {
            protocol_version, ..
        } => Outcome::error(bad_request(format!(
            "Protocol version {protocol_version} does not match daemon version {}",
            tp_contract::PROTOCOL_VERSION
        ))),
        _ => Outcome::error(bad_request("First request must be hello")),
    };
    let accepted = matches!(hello, Outcome::Ok { .. });
    if conn.send(Frame::response(id, hello)).await.is_err() || !accepted {
        return;
    }

    // Closing a socket cancels its manual probes. Session changes keep running.
    let mut probes = JoinSet::new();
    let (replies, mut ready) = mpsc::channel(tp_ipc::EVENT_BACKLOG);
    let mut events: Option<EventStream> = None;
    let mut seq: u64 = 0;

    loop {
        tokio::select! {
            biased;
            Some(result) = probes.join_next(), if !probes.is_empty() => {
                if result.is_err() { break; }
            }
            Some(reply) = ready.recv() => {
                if conn.send(reply).await.is_err() { break; }
            }
            frame = conn.next_frame() => {
                match frame {
                    Ok(Frame::Request { id, request }) => {
                        let outcome = match dispatch(&shared, &session, &mut events, id, request, &replies, &mut probes).await {
                            Ok(response) => Outcome::ok(response),
                            Err(error) => Outcome::error(error),
                        };
                        if conn.send(Frame::response(id, outcome)).await.is_err() {
                            break;
                        }
                    }
                    // A response or event from a client violates the frame protocol. Close the
                    // connection.
                    Ok(_) => {
                        tracing::debug!("Client sent a non-request frame. Closing connection.");
                        break;
                    }
                    Err(error) => {
                        // EOF is normal. Other I/O errors affect this connection only.
                        tracing::debug!(error = %error, "Finished reading connection");
                        break;
                    }
                }
            }
            event = recv_event(&mut events) => {
                match event {
                    Some(event) => {
                        seq += 1;
                        if conn.send(Frame::event(seq, event)).await.is_err() {
                            break;
                        }
                    }
                    // If the bus closes, stop reading requests.
                    None => break,
                }
            }
        }
    }
}

async fn recv_event(events: &mut Option<EventStream>) -> Option<Event> {
    match events {
        Some(stream) => stream.recv().await,
        // Without a subscription this branch remains pending so select only handles requests.
        None => std::future::pending().await,
    }
}

async fn dispatch(
    shared: &Arc<Shared>,
    session: &Handle,
    events: &mut Option<EventStream>,
    id: RequestId,
    request: Request,
    replies: &mpsc::Sender<Frame>,
    probes: &mut JoinSet<()>,
) -> Result<Response, ErrorBody> {
    let completion = || {
        replies
            .clone()
            .try_reserve_owned()
            .map(|permit| Completion { id, permit })
            .map_err(|_| conflict("Too many pending replies on this connection"))
    };
    Ok(match request {
        Request::Hello { .. } => return Err(bad_request("hello may only be sent once")),
        Request::Subscribe { topics } => {
            *events = Some(shared.bus.subscribe(&topics));
            Response::Subscribed { topics }
        }
        Request::Status => Response::Status(session.status().await),
        Request::ListNodes { source } => Response::Nodes {
            nodes: shared.catalog.lock().await.list(source.as_ref()),
        },
        Request::Connect { mode, .. } | Request::SwitchNode { mode, .. }
            if mode == RunMode::Tun && !CAPABILITIES.contains(&Capability::TunMode) =>
        {
            return Err(tp_contract::error::unsupported("VPN mode requires macOS"));
        }
        Request::Connect { node_id, mode } => {
            session
                .start(node_id, Intent::Connect(mode), completion()?)
                .await?;
            Response::Accepted
        }
        Request::Disconnect => {
            session.disconnect(completion()?).await?;
            Response::Accepted
        }
        Request::SwitchNode { node_id, mode } => {
            session
                .start(node_id, Intent::Switch(mode), completion()?)
                .await?;
            Response::Accepted
        }
        Request::ProbeNodes { node_ids } => {
            if probes.len() >= 16 {
                return Err(conflict("Too many pending probes on this connection"));
            }
            probes.spawn(shared.clone().manual_probes(node_ids, id, replies.clone()));
            Response::Accepted
        }
        Request::CachedProbes { node_ids } => {
            if node_ids.len() > 256 {
                return Err(bad_request("Request at most 256 cached probes at a time"));
            }
            let catalog = shared.catalog.lock().await;
            Response::Probes {
                results: node_ids
                    .iter()
                    .filter_map(|id| catalog.probe(id).cloned())
                    .collect(),
            }
        }
        Request::GetSettings => Response::Settings(shared.settings_view().await),
        Request::PatchSettings { patch } => {
            if patch.kill_switch.is_some() {
                if !cfg!(target_os = "macos") {
                    return Err(tp_contract::error::unsupported(
                        "Kill switch requires macOS",
                    ));
                }
                session.configure(patch).await?;
            } else {
                shared.patch_settings(&patch).await?;
            }
            Response::Ok { warning: None }
        }
        Request::ShareLink { target } => {
            let link = shared.share_link(target).await?;
            // Allow room for the response envelope and JSON escaping.
            if serde_json::to_string(&link).unwrap().len() + 128
                > tp_contract::MAX_FRAME_BYTES as usize
            {
                return Err(bad_request("This configuration is too large to share."));
            }
            Response::ShareLink { link }
        }
        Request::ListSubscriptions { summary } => {
            let mut subscriptions: Vec<_> = shared
                .catalog
                .lock()
                .await
                .subscriptions()
                .iter()
                .map(|record| subs::view(record, summary))
                .collect();
            fit_routing_previews(&mut subscriptions);
            Response::Subscriptions { subscriptions }
        }
        Request::DeleteNode { node_id } => {
            session.delete(PortalTarget::Portal(node_id)).await?;
            Response::Ok { warning: None }
        }
        Request::DeleteSubscription { id } => {
            session.delete(PortalTarget::Subscription(id)).await?;
            Response::Ok { warning: None }
        }
        Request::ImportNodes { payload } => {
            let (ids, warning) = shared.import_nodes(payload).await?;
            Response::NodesImported { ids, warning }
        }
        Request::AddSubscription { url } => {
            let (id, warning) = shared.add_subscription(url).await?;
            Response::SubscriptionAdded { id, warning }
        }
        Request::SetSubscriptionTcpRouting {
            id,
            enabled,
            fetched_at_ms,
        } => {
            shared.catalog.lock().await.set_tcp_routing(
                &id,
                enabled,
                fetched_at_ms,
                &shared.config.subscriptions_path(),
            )?;
            Response::Ok { warning: None }
        }
        Request::RefreshSubscription { id } => Response::Ok {
            warning: shared.refresh_subscription(id).await?,
        },
        Request::TailLogs { lines } => Response::Logs {
            logs: shared.tail_logs(lines).await,
        },
    })
}

fn fit_routing_previews(items: &mut [tp_contract::model::SubscriptionView]) {
    // Reserve room for the response envelope and the largest request ID.
    let oversized = |rows: &[_]| {
        serde_json::to_vec(rows)
            .is_ok_and(|bytes| bytes.len() + 128 > tp_contract::MAX_FRAME_BYTES as usize)
    };
    if !items.iter().any(|s| s.tcp_routing.is_some()) || !oversized(items) {
        return;
    }
    // Never present a partial set of possible bypasses.
    for view in items.iter_mut().filter_map(|s| s.tcp_routing.as_mut()) {
        if view
            .direct
            .as_ref()
            .is_some_and(|targets| !targets.is_empty())
        {
            view.direct = None;
        }
    }
    if oversized(items) {
        // Prefer visible controls for disabling active policies over optional details.
        for item in items {
            item.tcp_routing = item.tcp_routing.take().filter(|v| v.enabled);
            item.announcement = None;
            item.support_url = None;
            item.profile_web_page_url = None;
            item.usage = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::tests::{accept_status, daemon_config};
    use tokio::io::AsyncReadExt;

    #[test]
    fn large_catalog_keeps_enabled_routing_visible_and_revocable() {
        let mut row = subs::view(&subs::SubscriptionRecord::default(), false);
        row.tcp_routing = Some(tp_contract::model::TcpRoutingView {
            enabled: true,
            portals: 1,
            direct: Some(vec!["full:one.test".into()]),
        });
        row.announcement = Some("a".repeat(tp_contract::MAX_FRAME_BYTES as usize - 128));
        let mut items = vec![row];
        fit_routing_previews(&mut items);
        let routing = items[0].tcp_routing.as_ref().unwrap();
        assert!(routing.enabled);
        assert!(routing.direct.is_none());
        assert!(
            serde_json::to_vec(&items).unwrap().len() + 128
                <= tp_contract::MAX_FRAME_BYTES as usize
        );
    }

    #[tokio::test]
    async fn diagnostics_check_the_executable_and_only_request_helper_status() {
        let mut config = daemon_config("doctor");
        let path = config.state_dir.join("helper");
        config.xray_bin = config.state_dir.join("missing");
        let missing = diagnose(&config, 3, Some(&path)).await;
        assert!(!missing.xray_available);
        assert_eq!(missing.helper_available, Some(false));

        config.xray_bin = std::env::current_exe().unwrap();
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        assert_eq!(diagnose(&config, 3, None).await.helper_available, None);
        let helper = async {
            let mut socket = accept_status(&listener, None).await;
            assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
        };
        let (report, ()) = tokio::join!(diagnose(&config, 3, Some(&path)), helper);
        assert_eq!(report.portal_count, 3);
        assert!(report.xray_available);
        assert_eq!(report.helper_available, Some(true));
        std::fs::remove_dir_all(&config.state_dir).unwrap();
    }
}
