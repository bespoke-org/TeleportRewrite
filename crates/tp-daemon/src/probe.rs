//! Probes use an independent Xray process and never change the active session.
use crate::{now_ms, Shared};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{NodeId, ProbeResult, Stage};
use tp_contract::protocol::{Event, Frame, Outcome, RequestId, Response};
use tp_xray::probe::{ProbePlan, ProbeTarget, Prober};
use tp_xrayconf::OutboundSpec;

const BATCH: usize = 8;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

fn due(last: Option<&ProbeResult>, now: u64) -> bool {
    last.is_none_or(|sample| now.saturating_sub(sample.at_ms) >= DAY_MS)
}

// UDP connect asks macOS to pick a route on Xray's interface without sending a datagram.
// A local routing failure can otherwise look like a portal closing the SOCKS stream.
#[cfg(target_os = "macos")]
fn check_ipv4_route(interface: &str, target: Ipv4Addr) -> std::io::Result<()> {
    let name = std::ffi::CString::new(interface)?;
    // SAFETY: name is NUL-terminated and lives through the call.
    let index = std::num::NonZeroU32::new(unsafe { libc::if_nametoindex(name.as_ptr()) })
        .ok_or_else(std::io::Error::last_os_error)?;
    let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket2::SockRef::from(&socket).bind_device_by_index_v4(Some(index))?;
    socket.connect((target, 9))
}

impl Shared {
    pub(super) async fn schedule_probes(self: Arc<Self>) {
        let mut connection = self.bus.watch_connection();
        let mut timer = tokio::time::interval(Duration::from_secs(60));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        timer.tick().await;
        let mut next = 0;
        loop {
            timer.tick().await;
            let _probe = self.probe_lock.lock().await;
            let session = connection.borrow().clone();
            if !matches!(session.stage, Stage::Disconnected | Stage::Connected) {
                continue;
            }
            let ids: Vec<_> = {
                let catalog = self.catalog.lock().await;
                let now = now_ms();
                catalog
                    .unique_nodes()
                    // A local failure leaves no cached result. Still advance past that batch.
                    .skip(next)
                    .inspect(|_| next += 1)
                    .filter(|node| due(catalog.probe(&node.id), now))
                    .take(BATCH)
                    .map(|node| node.id.clone())
                    .collect()
            };
            if ids.len() < BATCH {
                next = 0;
            }
            tokio::select! {
                biased;
                _ = connection.wait_for(|v| v.stage != session.stage || v.datapath.pid != session.datapath.pid) => continue,
                _ = self.probe_flow(&ids, None) => {}
            }
        }
    }

    pub(super) async fn manual_probes(
        self: Arc<Self>,
        node_ids: Vec<NodeId>,
        id: RequestId,
        replies: mpsc::Sender<Frame>,
    ) {
        for ids in node_ids.chunks(BATCH) {
            // One full batch fits even if a slow reader stalls forwarding. Never
            // hold the shared probe lock waiting for the socket.
            let (tx, mut rx) = mpsc::channel(BATCH);
            let measure = async {
                let _probe = self.probe_lock.lock().await;
                self.probe_flow(ids, Some(&tx)).await;
                drop(tx);
            };
            let forward = async {
                while let Some(sample) = rx.recv().await {
                    let frame = Frame::response(id, Outcome::ok(Response::Probe { sample }));
                    if replies.send(frame).await.is_err() {
                        break;
                    }
                }
            };
            tokio::join!(measure, forward);
        }
        let _ = replies
            .send(Frame::response(
                id,
                Outcome::ok(Response::Ok { warning: None }),
            ))
            .await;
    }

    fn publish_probe(&self, result: ProbeResult, replies: Option<&mpsc::Sender<ProbeResult>>) {
        if let Some(tx) = replies {
            let _ = tx.try_send(result.clone());
        }
        self.bus.publish(Event::Probe { result });
    }

    async fn probe_flow(&self, ids: &[NodeId], replies: Option<&mpsc::Sender<ProbeResult>>) {
        let mut specs = Vec::new();
        for id in ids {
            match self.outbound_spec(id).await {
                // Each group owns its observer and tag namespace.
                Ok(spec) if spec.is_group() => self.run_probes(&[spec], replies).await,
                Ok(spec) => specs.push(spec),
                Err(error) => {
                    // Unknown IDs are untrusted input. Only the requester may see them.
                    if let Some(tx) = replies {
                        let _ = tx.try_send(ProbeResult::failed(id.clone(), error, now_ms()));
                    }
                }
            }
        }
        if !specs.is_empty() {
            self.run_probes(&specs, replies).await;
        }
    }

    async fn run_probes(
        &self,
        specs: &[OutboundSpec],
        replies: Option<&mpsc::Sender<ProbeResult>>,
    ) {
        let Err(error) = self.probe_batch(specs, replies).await else {
            return;
        };
        // A rejected configuration can contain one invalid outbound. Check its neighbors
        // independently. Keep Xray's raw diagnostics out of shared events.
        let retry = specs.len() > 1
            && matches!(
                error.code,
                ErrorCode::CoreExitedEarly | ErrorCode::Internal | ErrorCode::InvalidRequest
            );
        for spec in specs {
            let code = if retry {
                match self.probe_batch(std::slice::from_ref(spec), replies).await {
                    Ok(()) => continue,
                    Err(error) => error.code,
                }
            } else {
                error.code
            };
            let failure = ErrorBody::new(code, "Could not start the probe");
            self.report_probe(
                spec,
                ProbeResult::failed(spec.node_id.clone(), failure, now_ms()),
                replies,
            )
            .await;
        }
    }

    async fn report_probe(
        &self,
        spec: &OutboundSpec,
        mut result: ProbeResult,
        replies: Option<&mpsc::Sender<ProbeResult>>,
    ) {
        // Report local failures to the CLI without caching them.
        let unavailable = result
            .error
            .as_ref()
            .is_some_and(|e| e.code == ErrorCode::DatapathUnavailable);
        if !unavailable && !self.catalog.lock().await.record_probe(spec, &result) {
            result = ProbeResult::failed(
                spec.node_id.clone(),
                ErrorBody::new(ErrorCode::Conflict, "Portal changed during probe"),
                now_ms(),
            );
        }
        self.publish_probe(result, replies);
    }

    async fn probe_batch(
        &self,
        specs: &[OutboundSpec],
        replies: Option<&mpsc::Sender<ProbeResult>>,
    ) -> Result<(), ErrorBody> {
        // An update is a local failure, not a bad result to cache for this portal.
        let _bundle_lock = self
            .bundle
            .try_lock_shared()
            .map_err(|error| ErrorBody::new(ErrorCode::DatapathUnavailable, error.message))?;
        let base = (21000..22000)
            .step_by(BATCH)
            .find(|base| {
                (0..specs.len())
                    .all(|i| TcpListener::bind((Ipv4Addr::LOCALHOST, *base + i as u16)).is_ok())
            })
            .ok_or_else(|| ErrorBody::new(ErrorCode::DatapathUnavailable, "No free probe ports"))?;
        let interface = self.probe_interface.lock().await.clone();
        let interface = interface.as_deref();
        let (config_json, ports) = tp_xrayconf::generate_probe(specs, base, interface)?;
        let prober = Prober::new(&self.config.probe_url)?;
        let targets = specs
            .iter()
            .zip(ports)
            .map(|(spec, port)| ProbeTarget {
                node_id: spec.node_id.clone(),
                socks_addr: SocketAddr::from(([127, 0, 0, 1], port)),
            })
            .collect();
        let plan = ProbePlan {
            xray_bin: self.config.resolve_xray_bin()?,
            config_json,
            working_dir: self.config.state_dir.clone(),
            targets,
        };
        #[cfg(target_os = "macos")]
        let route = &std::sync::LazyLock::new(|| {
            interface.map_or(Ok(()), |name| {
                check_ipv4_route(name, Ipv4Addr::new(192, 0, 2, 1))
            })
        });
        // SOCKS may be ready before the first health report. If the fallback failed,
        // give the same core one probe window to find a healthy member before caching.
        let group = specs[0].is_group().then_some((&prober, &plan.targets[0]));
        let retry_at = tokio::time::Instant::now() + tp_xray::probe::PROBE_DEADLINE;
        prober
            .run(&plan, |mut result| async move {
                if let Some((prober, target)) = group.filter(|_| result.error.is_some()) {
                    tokio::time::sleep_until(retry_at).await;
                    result = prober.probe_one(target).await;
                }
                #[cfg(target_os = "macos")]
                let result = if result.error.is_some() && route.is_err() {
                    let error = ErrorBody::new(
                        ErrorCode::DatapathUnavailable,
                        "Could not verify a direct IPv4 route for probes",
                    );
                    ProbeResult::failed(result.node_id, error, now_ms())
                } else {
                    result
                };
                if let Some(spec) = specs.iter().find(|s| s.node_id == result.node_id) {
                    self.report_probe(spec, result, replies).await;
                }
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn route_check_requires_the_requested_interface() {
        check_ipv4_route("lo0", Ipv4Addr::LOCALHOST).unwrap();
        assert!(check_ipv4_route("missing-iface", Ipv4Addr::LOCALHOST).is_err());
    }

    #[test]
    fn successes_and_failures_are_due_after_one_day() {
        let id = NodeId::new("local");
        let error = ErrorBody::new(ErrorCode::Io, "timeout");
        assert!(due(None, 1000));
        for result in [
            ProbeResult::measured(id.clone(), 30, 1000),
            ProbeResult::failed(id, error, 1000),
        ] {
            assert!(!due(Some(&result), 1000 + DAY_MS - 1));
            assert!(due(Some(&result), 1000 + DAY_MS));
        }
    }
}
