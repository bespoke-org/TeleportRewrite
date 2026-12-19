use std::collections::HashSet;
use std::time::Duration;

use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{NodeId, ProbeResult};
use tp_contract::protocol::{Request, Response};
use tp_ipc::Client;

use super::{best_effort_labels, list, resolve};
use crate::{ipc::unexpected, output, print_json, Options};

pub(super) async fn run(
    client: &Client,
    opts: &Options,
    portals: Vec<String>,
    ids: Vec<String>,
) -> Result<(), ErrorBody> {
    let mut nodes = if portals.is_empty() {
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
    let mut replies = client.submit(Request::ProbeNodes { node_ids }).await?;
    let results = wait_for_probes(&mut replies, opts.timeout_ms, pending).await?;
    if opts.json {
        print_json(&results)?;
    } else {
        if nodes.is_empty() {
            nodes = best_effort_labels(client).await;
        }
        print!(
            "{}",
            output::probe_results(&nodes, &results, opts.verbose, output::columns())
        );
    }

    Ok(())
}

async fn wait_for_probes(
    replies: &mut tp_ipc::Replies,
    timeout_ms: u64,
    mut pending: HashSet<NodeId>,
) -> Result<Vec<ProbeResult>, ErrorBody> {
    let expected = pending.len();
    let waiting = async {
        let mut results = Vec::with_capacity(expected);
        loop {
            match replies.next_reply().await? {
                Response::Probe { sample } if pending.remove(&sample.node_id) => {
                    results.push(sample)
                }
                Response::Ok if pending.is_empty() => return Ok(results),
                _ => return Err(unexpected("portal test")),
            }
        }
    };

    tokio::time::timeout(Duration::from_millis(timeout_ms), waiting)
        .await
        .map_err(|_| {
            ErrorBody::new(
                ErrorCode::Io,
                format!("Timed out waiting for {expected} probe results after {timeout_ms}ms"),
            )
        })?
}
