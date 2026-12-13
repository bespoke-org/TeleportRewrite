//! Probes use an independent Xray process and never change the active session.
use crate::{now_ms, Shared};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{NodeId, ProbeResult};
use tp_contract::protocol::Event;
use tp_probe::{ProbePlan, ProbeTarget, Prober};
use tp_xrayconf::OutboundSpec;

const BATCH: usize = 8;

impl Shared {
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
