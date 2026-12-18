use std::time::Duration;

use tokio::sync::broadcast;
use tp_contract::error::{internal, ErrorBody, ErrorCode};
use tp_contract::model::{NodeId, ProbeResult};
use tp_contract::protocol::{Event, Request};
use tp_ipc::Client;

use super::{labels_after_action, list, resolve};
use crate::{ipc::submit, output, print_json, Options};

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
    let mut seen = std::collections::HashSet::new();
    node_ids.retain(|id| seen.insert(id.clone()));
    let events = submit(
        client,
        Request::ProbeNodes {
            node_ids: node_ids.clone(),
        },
        "portal test",
    )
    .await?;
    let results = wait_for_probes(events, opts.timeout_ms, node_ids).await?;
    if opts.json {
        print_json(&results)?;
    } else {
        if nodes.is_empty() {
            nodes = labels_after_action(client).await;
        }
        print!(
            "{}",
            output::probe_results(&nodes, &results, opts.verbose, output::columns())
        );
    }

    Ok(())
}

/// Other clients and the scheduler share the event stream. Count each requested ID once.
async fn wait_for_probes(
    mut events: broadcast::Receiver<Event>,
    timeout_ms: u64,
    mut pending: Vec<NodeId>,
) -> Result<Vec<ProbeResult>, ErrorBody> {
    let expected = pending.len();
    let waiting = async {
        let mut results = Vec::with_capacity(expected);
        while results.len() < expected {
            match events.recv().await {
                Ok(Event::Probe { result }) => {
                    if let Some(index) = pending.iter().position(|id| id == &result.node_id) {
                        pending.swap_remove(index);
                        results.push(result);
                    }
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(ErrorBody::new(
                        ErrorCode::Io,
                        format!(
                            "Event stream closed after {}/{} probe results",
                            results.len(),
                            expected
                        ),
                    ));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    return Err(internal(format!(
                        "Event stream lagged while waiting for probes; skipped {skipped} events"
                    )));
                }
            }
        }
        Ok(results)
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

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn probe_ignores_unrelated_and_repeated_samples() {
        let (tx, rx) = broadcast::channel(8);
        for id in ["other", "b", "b", "a"] {
            tx.send(Event::Probe {
                result: ProbeResult::measured(NodeId::new(id), 10, 1),
            })
            .unwrap();
        }
        let results = wait_for_probes(rx, 100, vec![NodeId::new("a"), NodeId::new("b")])
            .await
            .unwrap();
        assert_eq!(results[0].node_id.as_str(), "b");
        assert_eq!(results[1].node_id.as_str(), "a");
    }
}
