use std::collections::HashMap;
use std::fmt::Write;

use tp_contract::error::{conflict, not_found, ErrorBody};
use tp_contract::model::{
    Capability, NodeId, NodeSource, NodeView, ProbeResult, SettingsView, Stage, SubscriptionView,
};
use tp_contract::protocol::{Request, Response};
use tp_ipc::Client;

use crate::{
    output::{self, clean},
    status, unexpected,
};

pub(super) async fn list(client: &Client) -> Result<Vec<NodeView>, ErrorBody> {
    match client.request(Request::ListNodes { source: None }).await? {
        Response::Nodes { nodes } => Ok(nodes),
        _ => Err(unexpected("portal list")),
    }
}

pub(super) async fn subscriptions(client: &Client) -> Result<Vec<SubscriptionView>, ErrorBody> {
    match client.request(Request::ListSubscriptions).await? {
        Response::Subscriptions { subscriptions } => Ok(subscriptions),
        _ => Err(unexpected("subscription list")),
    }
}

pub(super) async fn settings(client: &Client) -> Result<SettingsView, ErrorBody> {
    match client.request(Request::GetSettings).await? {
        Response::Settings(settings) => Ok(settings),
        _ => Err(unexpected("settings get")),
    }
}

// A display name can also be the ID of another portal. Never guess which one the user meant.
pub(super) fn resolve(nodes: &[NodeView], value: &str) -> Result<NodeId, ErrorBody> {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| node.name == value || node.id.as_str() == value)
        .collect();
    match matches.as_slice() {
        [] => Err(not_found(format!(
            "No portal matches {value:?}. Run `tp portal list` to see available portals."
        ))),
        [node] => Ok(node.id.clone()),
        _ => {
            let mut message = format!("Multiple portals match {value:?}. Choose one with --id:");
            for node in matches {
                let _ = write!(
                    message,
                    "\n  {}  {}  {}",
                    clean(&node.name),
                    clean(&node.endpoint),
                    clean(node.id.as_str())
                );
            }
            Err(conflict(message))
        }
    }
}

pub(super) async fn summary(client: &Client, nodes: &[NodeView], verbose: bool) -> String {
    let has_subscriptions = nodes
        .iter()
        .any(|n| matches!(n.source, Some(NodeSource::Subscription { .. })));
    let sources = if has_subscriptions
        && client
            .hello()
            .capabilities
            .contains(&Capability::Subscriptions)
    {
        subscriptions(client).await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let samples = cached_probes(client, nodes).await;
    let active = status(client)
        .await
        .ok()
        .filter(|v| v.stage == Stage::Connected)
        .and_then(|v| v.node_id);
    let columns = terminal_size::terminal_size_of(std::io::stdout())
        .map_or(120, |(width, _)| usize::from(width.0));
    output::portal_list(nodes, active.as_ref(), &sources, &samples, verbose, columns)
}

async fn cached_probes(client: &Client, nodes: &[NodeView]) -> HashMap<NodeId, ProbeResult> {
    let mut samples = HashMap::new();
    if client
        .hello()
        .capabilities
        .contains(&Capability::ProbeCache)
    {
        // The daemon limits cached_probes to 256 IDs. A missing sample must never trigger a test.
        for batch in nodes.chunks(256) {
            let node_ids = batch.iter().map(|n| n.id.clone()).collect();
            let Ok(Response::Probes { results }) =
                client.request(Request::CachedProbes { node_ids }).await
            else {
                break;
            };
            for sample in results {
                samples.insert(sample.node_id.clone(), sample);
            }
        }
    }
    samples
}
