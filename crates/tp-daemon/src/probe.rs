//! Probes use an independent Xray process and never change the active session.
use crate::{now_ms, Shared};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::time::Duration;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{ConnectionView, NodeId, ProbeResult, Stage};
use tp_contract::protocol::Event;
use tp_probe::{ProbePlan, ProbeTarget, Prober};
use tp_xrayconf::OutboundSpec;

const BATCH: usize = 8;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

fn interval(priority: bool, since_use: u64, failed: bool) -> u64 {
    if priority {
        5 * MINUTE
    } else if failed {
        DAY
    } else if since_use < DAY {
        15 * MINUTE
    } else if since_use < 7 * DAY {
        HOUR
    } else if since_use < 30 * DAY {
        6 * HOUR
    } else {
        DAY
    }
}

fn eligible(view: &ConnectionView, id: &NodeId) -> bool {
    // The active tunnel only bypasses its own endpoint. Measuring another portal
    // through it would include both hops and charge traffic to both accounts.
    view.stage == Stage::Disconnected
        || (view.stage == Stage::Connected && view.node_id.as_ref() == Some(id))
}

impl Shared {
    pub(super) async fn schedule_probes(
        self: Arc<Self>,
        mut visible: tokio::sync::watch::Receiver<Vec<NodeId>>,
    ) {
        let mut used = HashMap::new();
        let mut connection = self.bus.watch_connection();
        let mut timer = tokio::time::interval(Duration::from_secs(60));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        timer.tick().await;
        loop {
            let view = connection.borrow_and_update().clone();
            if let (Stage::Connected, Some(id)) = (view.stage, &view.node_id) {
                used.insert(id.clone(), now_ms());
            }
            // Keep just the latest picker request during rapid scrolling. One background
            // batch per minute bounds work after wake and on large imports.
            let requested = tokio::select! {
                _ = timer.tick() => None,
                _ = visible.changed() => Some(visible.borrow_and_update().clone()),
                _ = connection.changed() => continue,
            };
            let _probe = self.probe_lock.lock().await;
            let now = now_ms();
            used.retain(|_, at| now.saturating_sub(*at) < 30 * DAY);
            let ids = {
                let catalog = self.catalog.lock().await;
                let priority = requested.is_some() || view.stage == Stage::Connected;
                let mut ids = match requested {
                    Some(ids) => ids,
                    None if view.stage == Stage::Disconnected => catalog.ids(),
                    None => view.node_id.clone().into_iter().collect(),
                };
                ids.retain(|id| {
                    if !eligible(&view, id) {
                        return false;
                    }
                    // The temporary core does not share the tunnel's pinned DNS answers.
                    if view.stage == Stage::Connected
                        && catalog
                            .get_parsed(id)
                            .is_none_or(|node| node.endpoint.parse::<SocketAddr>().is_err())
                    {
                        return false;
                    }
                    let age = used.get(id).map_or(u64::MAX, |at| now.saturating_sub(*at));
                    catalog.probe(id).is_none_or(|p| {
                        now.saturating_sub(p.at_ms) >= interval(priority, age, p.error.is_some())
                    })
                });
                if !priority {
                    ids.sort_by_key(|id| {
                        (!used.contains_key(id), catalog.probe(id).map(|p| p.at_ms))
                    });
                    ids.truncate(BATCH);
                }
                ids
            };
            for batch in ids.chunks(BATCH) {
                tokio::select! {
                    biased;
                    _ = connection.wait_for(|next| next.stage != view.stage || next.node_id != view.node_id) => break,
                    _ = self.probe_flow(batch) => {}
                }
            }
        }
    }

    pub(super) fn start_probe(self: &Arc<Self>, node_ids: Vec<NodeId>) {
        let shared = Arc::clone(self);
        tokio::spawn(async move {
            for ids in node_ids.chunks(BATCH) {
                let _probe = shared.probe_lock.lock().await;
                shared.probe_flow(ids).await;
            }
        });
    }

    async fn probe_flow(&self, ids: &[NodeId]) {
        let mut specs = Vec::new();
        for id in ids {
            match self.outbound_spec(id).await {
                Ok(spec) => specs.push(spec),
                Err(error) => {
                    let result = ProbeResult::failed(id.clone(), error, now_ms());
                    self.bus.publish(Event::Probe { result });
                }
            }
        }
        if specs.is_empty() {
            return;
        }
        let Err(error) = self.probe_batch(&specs).await else {
            return;
        };
        // A rejected configuration can contain one invalid outbound. Check its neighbors
        // independently. Keep Xray's raw diagnostics out of shared events.
        let retry = specs.len() > 1
            && matches!(error.code, ErrorCode::CoreExitedEarly | ErrorCode::Internal);
        for spec in &specs {
            let code = if retry {
                match self.probe_batch(std::slice::from_ref(spec)).await {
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
            )
            .await;
        }
    }

    async fn report_probe(&self, spec: &OutboundSpec, mut result: ProbeResult) {
        if !self.catalog.lock().await.record_probe(spec, &result) {
            result = ProbeResult::failed(
                spec.node_id.clone(),
                ErrorBody::new(ErrorCode::Conflict, "Portal changed during probe"),
                now_ms(),
            );
        }
        self.bus.publish(Event::Probe { result });
    }

    async fn probe_batch(&self, specs: &[OutboundSpec]) -> Result<(), ErrorBody> {
        // Don't mistake an existing SOCKS listener for our temporary core.
        let base = (21000..22000)
            .step_by(BATCH)
            .find(|base| {
                (0..specs.len())
                    .all(|i| TcpListener::bind((Ipv4Addr::LOCALHOST, *base + i as u16)).is_ok())
            })
            .ok_or_else(|| ErrorBody::new(ErrorCode::Io, "No free probe ports"))?;
        let (config_json, ports) = tp_xrayconf::generate_probe(specs, base)?;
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
        prober
            .run(&plan, |result| async move {
                if let Some(spec) = specs.iter().find(|s| s.node_id == result.node_id) {
                    self.report_probe(spec, result).await;
                }
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prioritize_visible_and_active_portals_and_back_off_failures() {
        assert_eq!(interval(true, 30 * DAY, true), 5 * MINUTE);
        assert_eq!(interval(false, 0, false), 15 * MINUTE);
        assert_eq!(interval(false, DAY, false), HOUR);
        assert_eq!(interval(false, 7 * DAY, false), 6 * HOUR);
        assert_eq!(interval(false, 30 * DAY, false), DAY);
        assert_eq!(interval(false, 0, true), DAY);
    }

    #[test]
    fn avoid_nested_tunnels_and_transitions() {
        let id = NodeId::new("active");
        let other = NodeId::new("other");
        let mut view = ConnectionView::default();
        assert!(eligible(&view, &other));
        view.node_id = Some(id.clone());
        view.stage = Stage::Connecting;
        assert!(!eligible(&view, &id));
        view.stage = Stage::Connected;
        assert!(eligible(&view, &id));
        assert!(!eligible(&view, &other));
        view.stage = Stage::Disconnecting;
        assert!(!eligible(&view, &id));
    }
}
