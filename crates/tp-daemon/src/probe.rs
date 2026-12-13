//! Probes use an independent Xray process and never change the active session.
use crate::{now_ms, storage, Shared};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{NodeId, ProbeResult, Stage};
use tp_contract::protocol::Event;
use tp_nodes::Catalog;
use tp_probe::{ProbePlan, ProbeTarget, Prober};
use tp_xrayconf::OutboundSpec;

const BATCH: usize = 8;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

fn due(last: Option<&ProbeResult>, now: u64) -> bool {
    last.is_none_or(|sample| now.saturating_sub(sample.at_ms) >= DAY_MS)
}

// A disposable cache across clean restarts. Never store the portal, credentials or
// diagnostic text. A changed configuration (or a different hash implementation) misses.
#[derive(serde::Serialize, serde::Deserialize)]
struct Sample {
    key: u64,
    at_ms: u64,
    ttfb_ms: Option<u32>,
}

pub(super) async fn restore(catalog: &mut Catalog, path: &Path) {
    let Ok(samples) = storage::read_records::<Sample>(path).await else {
        return;
    };
    let now = now_ms();
    let samples: HashMap<_, _> = samples
        .into_iter()
        .filter(|s| s.at_ms <= now && now - s.at_ms < DAY_MS)
        .map(|s| (s.key, s))
        .collect();
    if samples.is_empty() {
        return;
    }
    catalog.restore_probes(|key, id| {
        let sample = samples.get(&key)?;
        let id = id.clone();
        Some(match sample.ttfb_ms {
            Some(ms) => ProbeResult::measured(id, ms, sample.at_ms),
            None => ProbeResult::failed(
                id,
                ErrorBody::new(ErrorCode::Io, "Probe failed"),
                sample.at_ms,
            ),
        })
    });
}

pub(super) async fn save(catalog: &Catalog, path: &Path) {
    // A custom subscription file may already occupy either path.
    if path.with_extension("json.tmp").exists()
        || storage::read_records::<Sample>(path).await.is_err()
    {
        return;
    }
    let samples: Vec<_> = catalog
        .probes()
        .map(|(key, result)| Sample {
            key: *key,
            at_ms: result.at_ms,
            ttfb_ms: result.ttfb_ms,
        })
        .collect();
    if !samples.is_empty() && storage::write_json(path, &samples).is_err() {
        tracing::warn!("Could not save probe cache");
    }
}

impl Shared {
    pub(super) async fn schedule_probes(
        self: Arc<Self>,
        mut visible: tokio::sync::watch::Receiver<Vec<NodeId>>,
    ) {
        let mut connection = self.bus.watch_connection();
        let mut timer = tokio::time::interval(Duration::from_secs(60));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        timer.tick().await;
        loop {
            // A visible row can move ahead in the queue, never shorten the daily interval.
            let requested = tokio::select! {
                _ = timer.tick() => None,
                _ = visible.changed() => Some(visible.borrow_and_update().clone()),
            };
            let _probe = self.probe_lock.lock().await;
            if !matches!(
                connection.borrow_and_update().stage,
                Stage::Disconnected | Stage::Connected
            ) {
                continue;
            }
            let ids = {
                let catalog = self.catalog.lock().await;
                let now = now_ms();
                let ready = |id: &NodeId| due(catalog.probe(id), now);
                match requested {
                    Some(mut ids) => {
                        ids.retain(ready);
                        ids
                    }
                    None => catalog
                        .unique_nodes()
                        .map(|node| &node.id)
                        .filter(|id| ready(id))
                        .take(BATCH)
                        .cloned()
                        .collect(),
                }
            };
            for batch in ids.chunks(BATCH) {
                tokio::select! {
                    biased;
                    _ = connection.changed() => break,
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
            && matches!(
                error.code,
                ErrorCode::CoreExitedEarly | ErrorCode::Internal | ErrorCode::InvalidRequest
            );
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
        let interface = self.probe_interface.lock().await.clone();
        let (config_json, ports) = tp_xrayconf::generate_probe(specs, base, interface.as_deref())?;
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

    #[tokio::test]
    async fn restart_reuses_only_current_samples_for_unchanged_portals() {
        use tp_contract::model::NodeSource;
        let config = crate::helper::tests::daemon_config("probe-cache");
        let path = config.state_dir.join("probes.json");
        let mut catalog = Catalog::new();
        let mut nodes = tp_subs::parse_links(
            "trojan://secret@127.0.0.1:1#one\ntrojan://secret@127.0.0.1:2#two",
        )
        .unwrap();
        catalog.replace_source(NodeSource::Manual, nodes.clone());
        let now = now_ms();
        catalog.restore_probes(|_, id| Some(ProbeResult::measured(id.clone(), 42, now)));
        save(&catalog, &path).await;
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("secret") && !text.contains(nodes[0].id.as_str()));
        nodes[1].outbound["settings"] = serde_json::json!({});
        let mut restarted = Catalog::new();
        restarted.replace_source(NodeSource::Manual, nodes.clone());
        restore(&mut restarted, &path).await;
        assert_eq!(restarted.probe(&nodes[0].id).unwrap().ttfb_ms, Some(42));
        assert!(restarted.probe(&nodes[1].id).is_none());
        std::fs::write(&path, "existing subscription").unwrap();
        save(&catalog, &path).await;
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "existing subscription"
        );
        std::fs::remove_dir_all(config.state_dir).unwrap();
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
