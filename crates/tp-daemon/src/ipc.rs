//! Local client protocol and event delivery.
use crate::catalog::PortalSource;
use crate::subs;
use crate::{
    session::{Handle, Intent},
    Shared,
};
use std::sync::Arc;
use tp_bus::EventStream;
use tp_contract::error::{bad_request, ErrorBody};
use tp_contract::model::{Capability, DaemonHello};
use tp_contract::protocol::{Event, Frame, Outcome, Request, Response};
use tp_ipc::Connection;

impl Shared {
    fn hello(&self) -> DaemonHello {
        DaemonHello {
            daemon_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: tp_contract::PROTOCOL_VERSION,
            // Advertise only implemented capabilities. Clients use this list to decide which
            // actions to show.
            // T2 enabled the TUN entry point on 2026-10-01. Real-Mac acceptance of helper
            // installation and rollback, utun, routes and DNS remains outstanding.
            // SubscriptionFetch uses /usr/bin/curl and has local HTTP end-to-end coverage in
            // tests/e2e_real_xray.rs.
            capabilities: vec![
                // ProxyMode remains available internally for real-Xray SOCKS traffic tests in
                // unprivileged CI. The 2026-10-16 product decision limits UI and CLI connect
                // operations to TUN.
                Capability::ProxyMode,
                Capability::TunMode,
                Capability::Stats,
                Capability::Probe,
                Capability::ProbeRefresh,
                Capability::ProbeCache,
                Capability::Subscriptions,
                // Advertise offline manual import so the UI can show its paste action even with an
                // empty catalog.
                Capability::NodeImport,
                // Advertise curl-based remote fetching separately from local NodeImport; they have
                // different network requirements.
                Capability::SubscriptionFetch,
                Capability::PortalDeletion,
            ],
            pid: std::process::id(),
            started_at_ms: self.started_at_ms,
        }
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
            protocol_version, ..
        } if protocol_version == tp_contract::PROTOCOL_VERSION => {
            Outcome::ok(Response::Hello(shared.hello()))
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

    let mut events: Option<EventStream> = None;
    let mut seq: u64 = 0;

    loop {
        tokio::select! {
            biased;
            frame = conn.next_frame() => {
                match frame {
                    Ok(Frame::Request { id, request }) => {
                        let outcome = match dispatch(&shared, &session, &mut events, request).await {
                            Ok(response) => Outcome::ok(response),
                            Err(error) => Outcome::error(error),
                        };
                        if conn.send(Frame::response(id, outcome)).await.is_err() {
                            break;
                        }
                    }
                    // A response or event from a client violates the frame protocol. Close the
                    // connection.
                    Ok(other) => {
                        tracing::debug!(?other, "Client sent a non-request frame. Closing connection.");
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
    request: Request,
) -> Result<Response, ErrorBody> {
    Ok(match request {
        Request::Hello { .. } => return Err(bad_request("hello may only be sent once")),
        Request::Subscribe { topics } => {
            *events = Some(shared.bus.subscribe(&topics));
            Response::Subscribed { topics }
        }
        Request::Status => Response::Status(session.status().await),
        Request::ListNodes { source } => {
            let catalog = shared.catalog.lock().await;
            let nodes = match source {
                Some(source) => catalog.list_from(&source),
                None => catalog.list(),
            };
            Response::Nodes { nodes }
        }
        Request::Connect { node_id, mode } => {
            session.start(node_id, Intent::Connect(mode)).await?;
            Response::Accepted
        }
        Request::Disconnect => {
            session.disconnect().await?;
            Response::Accepted
        }
        Request::SwitchNode { node_id } => {
            session.start(node_id, Intent::Switch).await?;
            Response::Accepted
        }
        Request::ProbeNodes { node_ids } => {
            shared.start_probe(node_ids);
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
        Request::RefreshProbes { mut node_ids } => {
            // Only return the visible rows. The full catalog can already be near 1 MiB.
            node_ids.truncate(16);
            let mut seen = std::collections::HashSet::new();
            node_ids.retain(|id| seen.insert(id.clone()));
            let catalog = shared.catalog.lock().await;
            let results = node_ids
                .iter()
                .filter_map(|id| catalog.probe(id).cloned())
                .collect();
            shared.visible.send_replace(node_ids);
            Response::Probes { results }
        }
        Request::GetSettings => Response::Settings(shared.settings_view().await),
        Request::PatchSettings { patch } => {
            shared.patch_settings(&patch).await?;
            Response::Ok
        }
        Request::ListSubscriptions => Response::Subscriptions {
            subscriptions: shared
                .subscriptions
                .lock()
                .await
                .iter()
                .map(subs::view)
                .collect(),
        },
        Request::DeleteNode { node_id } => {
            session.delete(PortalSource::Manual(node_id)).await?;
            Response::Ok
        }
        Request::DeleteSubscription { id } => {
            session.delete(PortalSource::Subscription(id)).await?;
            Response::Ok
        }
        Request::ImportNodes { payload } => Response::NodesImported {
            ids: shared.import_nodes(payload).await?,
        },
        Request::AddSubscription { url } => Response::SubscriptionAdded {
            id: shared.add_subscription(url).await?,
        },
        Request::RefreshSubscription { id } => {
            shared.refresh_subscription(id).await?;
            Response::Ok
        }
        Request::TailLogs { lines } => Response::Logs {
            logs: shared.tail_logs(lines).await,
        },
    })
}
