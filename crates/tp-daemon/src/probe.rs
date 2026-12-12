//! Probes use an independent Xray process and never change the active session.
use crate::{now_ms, Shared};
use std::net::SocketAddr;
use std::sync::Arc;
use tp_contract::error::ErrorBody;
use tp_contract::model::{LogLevel, NodeId, ProbeResult};
use tp_contract::protocol::Event;
use tp_probe::{ProbePlan, ProbeTarget, Prober};
use tp_xrayconf::OutboundSpec;

const PROBE_BASE_PORT: u16 = 21000;

impl Shared {
    pub(super) fn start_probe(self: &Arc<Self>, node_ids: Vec<NodeId>) {
        let shared = Arc::clone(self);
        tokio::spawn(async move { shared.probe_flow(node_ids).await });
    }

    /// Measure TTFB sequentially through an auxiliary core with a SOCKS listener per node.
    async fn probe_flow(self: &Arc<Self>, node_ids: Vec<NodeId>) {
        let _probe = self.probe_lock.lock().await;

        let mut specs = Vec::new();
        for id in &node_ids {
            match self.outbound_spec(id).await {
                Ok(spec) => specs.push(spec),
                // Report a missing node individually and continue with the rest of the batch.
                Err(error) => self.publish_probe_failure(id.clone(), error).await,
            }
        }
        if specs.is_empty() {
            return;
        }

        match self.probe_batch(&specs).await {
            Ok(results) => {
                for result in results {
                    self.bus.publish(Event::Probe { result });
                }
            }
            Err(error) => {
                // Report an auxiliary core startup or configuration failure for each node.
                for spec in specs {
                    self.publish_probe_failure(spec.node_id, error.clone())
                        .await;
                }
            }
        }
    }

    /// Run one temporary Xray for all nodes. A setup error applies to the whole batch.
    async fn probe_batch(&self, specs: &[OutboundSpec]) -> Result<Vec<ProbeResult>, ErrorBody> {
        let (config_json, ports) = tp_xrayconf::generate_probe(specs, PROBE_BASE_PORT)?;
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
        prober.run(&plan).await
    }

    async fn publish_probe_failure(&self, node_id: NodeId, error: ErrorBody) {
        let result = ProbeResult::failed(node_id, error, now_ms());
        self.bus.publish(Event::Probe { result });
        // A probe failure does not change the session. Log it and send its cause in the Probe
        // event.
        self.log_daemon(
            LogLevel::Warn,
            "Node probe failed (see the Probe event for the cause)",
        )
        .await;
    }
}
