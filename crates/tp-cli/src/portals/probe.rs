use std::collections::HashSet;
use tokio::time::Instant;

use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{NodeId, NodeView, ProbeResult};
use tp_contract::protocol::{Request, Response};
use tp_ipc::Client;

use super::{list, resolve};
use crate::ipc::unexpected;

pub(crate) async fn measure(
    client: &Client,
    portals: Vec<String>,
    ids: Vec<String>,
    deadline: Instant,
) -> Result<(Vec<NodeView>, Vec<ProbeResult>), ErrorBody> {
    let nodes = if portals.is_empty() {
        Vec::new()
    } else {
        list(client).await?
    };
    let mut node_ids: Vec<NodeId> = ids.into_iter().map(NodeId::new).collect();
    for portal in portals {
        node_ids.push(resolve(&nodes, &portal, "--id")?);
    }
    let mut pending = HashSet::new();
    node_ids.retain(|id| pending.insert(id.clone()));
    if Instant::now() >= deadline {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            "Timed out before testing portals.",
        ));
    }
    let mut replies = client.submit(Request::ProbeNodes { node_ids }).await?;
    let mut results = Vec::with_capacity(pending.len());
    loop {
        match replies.next_reply().await? {
            Response::Probe { sample } if pending.remove(&sample.node_id) => results.push(sample),
            Response::Ok { warning: None } if pending.is_empty() => break,
            _ => return Err(unexpected("portal test")),
        }
    }
    Ok((nodes, results))
}
