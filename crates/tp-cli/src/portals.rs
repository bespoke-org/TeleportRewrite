use std::collections::HashMap;
use std::fmt::Write;

use tp_contract::error::{conflict, not_found, ErrorBody};
use tp_contract::model::{
    Capability, ConnectionView, NodeId, NodeSource, NodeView, ProbeResult, SettingsView, Stage,
    SubscriptionView,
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

pub(super) async fn labels_after_action(client: &Client) -> Vec<NodeView> {
    match tokio::time::timeout(crate::LABEL_TIMEOUT, list(client)).await {
        Ok(Ok(nodes)) => nodes,
        _ => Vec::new(),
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
pub(super) fn resolve(nodes: &[NodeView], value: &str, id_flag: &str) -> Result<NodeId, ErrorBody> {
    let matches: Vec<_> = nodes
        .iter()
        .filter(|node| node.id.as_str() == value || output::matches_label(node, value))
        .collect();
    match matches.as_slice() {
        [] => Err(not_found(format!(
            "No portal matches {value:?}. Run `tp portal list` to see available portals."
        ))),
        [node] if node.name == value || node.id.as_str() == value => Ok(node.id.clone()),
        [node] => Err(conflict(format!(
            "The displayed name contains replacement characters. Use {id_flag} {}.",
            clean(node.id.as_str())
        ))),
        _ => {
            let mut message =
                format!("Multiple portals match {value:?}. Choose one with {id_flag}:");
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

async fn sources(client: &Client, nodes: &[NodeView]) -> Vec<SubscriptionView> {
    let has_subscriptions = nodes
        .iter()
        .any(|n| matches!(n.source, Some(NodeSource::Subscription { .. })));
    if has_subscriptions
        && client
            .hello()
            .capabilities
            .contains(&Capability::Subscriptions)
    {
        subscriptions(client).await.unwrap_or_default()
    } else {
        Vec::new()
    }
}

pub(super) struct StatusPortal {
    pub node: NodeView,
    pub label: String,
    pub source: String,
}

pub(super) async fn status_portal(
    client: &Client,
    view: &ConnectionView,
    verbose: bool,
) -> Option<StatusPortal> {
    // A saved selection can differ from the live session or its recovery target.
    let id = if view.stage == Stage::Disconnected {
        settings(client).await.ok()?.selected_node?
    } else {
        view.node_id.clone()?
    };
    let nodes = list(client).await.ok()?;
    let label = output::label(&nodes, &id);
    let mut node = nodes.into_iter().find(|n| n.id == id)?;
    let subscriptions = sources(client, std::slice::from_ref(&node)).await;
    let source = match &node.source {
        Some(NodeSource::Subscription { id }) => subscriptions
            .iter()
            .find(|s| s.id == *id)
            .map(output::subscription_name)
            .unwrap_or_else(|| "Subscription".into()),
        _ => "Standalone".into(),
    };
    if verbose && view.stage == Stage::Connected {
        node.probe = cached_probes(client, std::slice::from_ref(&node))
            .await
            .remove(&id);
    }
    Some(StatusPortal {
        node,
        label,
        source,
    })
}

pub(super) async fn summary(client: &Client, nodes: &[NodeView], verbose: bool) -> String {
    let sources = sources(client, nodes).await;
    let samples = cached_probes(client, nodes).await;
    let active = status(client)
        .await
        .ok()
        .filter(|v| v.stage == Stage::Connected)
        .and_then(|v| v.node_id);
    output::portal_list(
        nodes,
        active.as_ref(),
        &sources,
        &samples,
        verbose,
        output::columns(),
    )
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
