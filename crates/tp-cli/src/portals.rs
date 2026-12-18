use std::collections::HashMap;
use std::fmt::Write;
use std::time::SystemTime;

use tp_contract::error::{bad_request, conflict, not_found, ErrorBody};
use tp_contract::model::{
    timestamp_ms, Capability, ConnectionView, NodeId, NodeSource, NodeView, ProbeResult, Stage,
    SubscriptionView, Topic,
};
use tp_contract::protocol::{Request, Response};
use tp_ipc::Client;

use crate::{
    args::PortalSort,
    ipc::{request_ok, status, unexpected},
    output::{self, clean},
    print_json, read_payload, settings, subscriptions, Options, PortalCommand, PortalFilters,
};

mod probe;

pub(super) async fn run(opts: &Options, command: PortalCommand) -> Result<(), ErrorBody> {
    let client;
    match command {
        PortalCommand::List(filters) => {
            client = opts.open(None, &[]).await?;
            display(&client, None, &filters, opts.json, opts.verbose).await?;
        }
        PortalCommand::Search { query, filters } => {
            client = opts.open(None, &[]).await?;
            display(&client, Some(&query), &filters, opts.json, opts.verbose).await?;
        }
        PortalCommand::Show { portal, id } => {
            client = opts.open(None, &[]).await?;
            let mut nodes = list(&client).await?;
            let id = match id {
                Some(id) => NodeId::new(id),
                None => resolve(&nodes, portal.as_deref().unwrap_or_default(), "--id")?,
            };
            nodes.retain(|node| node.id == id);
            let item = overview(&client, nodes)
                .await
                .into_iter()
                .next()
                .ok_or_else(|| {
                    not_found("Portal not found. Run `tp portal list -v` to see IDs.")
                })?;
            if opts.json {
                print_json(&item)?;
            } else {
                print!(
                    "{}",
                    output::portal_details(&item, timestamp_ms(SystemTime::now()))
                );
            }
        }
        PortalCommand::Add { mut payload } => {
            read_payload(&mut payload)?;
            client = opts.open(Some(Capability::NodeImport), &[]).await?;
            let reply = client.request(Request::ImportNodes { payload }).await?;
            let Response::NodesImported { ids } = &reply else {
                return Err(unexpected("portal add"));
            };
            if opts.json {
                print_json(&reply)?;
            } else {
                match ids.len() {
                    0 => println!("No new portals added"),
                    1 => println!("Added 1 portal"),
                    n => println!("Added {n} portals"),
                }
                if opts.verbose {
                    for id in ids {
                        println!("  {}", output::clean(id.as_str()));
                    }
                }
            }
        }
        PortalCommand::Test { portals, ids } => {
            if portals.is_empty() && ids.is_empty() {
                return Err(bad_request(
                    "Specify at least one portal. Run `tp portal list` to see available portals.",
                ));
            }
            client = opts.open(Some(Capability::Probe), &[Topic::Probe]).await?;
            probe::run(&client, opts, portals, ids).await?;
        }
        PortalCommand::Delete { id } => {
            client = opts.open(Some(Capability::PortalDeletion), &[]).await?;
            let node_id = NodeId::new(id);
            request_ok(
                &client,
                Request::DeleteNode {
                    node_id: node_id.clone(),
                },
            )
            .await?;
            opts.confirm(format_args!(
                "Deleted portal {}",
                output::clean(node_id.as_str())
            ))?;
        }
    }
    client.close().await;
    Ok(())
}

pub(super) async fn list(client: &Client) -> Result<Vec<NodeView>, ErrorBody> {
    list_from(client, None).await
}

pub(super) async fn list_from(
    client: &Client,
    source: Option<NodeSource>,
) -> Result<Vec<NodeView>, ErrorBody> {
    match client.request(Request::ListNodes { source }).await? {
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
        subscriptions::list(client).await.unwrap_or_default()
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
        settings::get(client).await.ok()?.selected_node?
    } else {
        view.node_id.clone()?
    };
    let nodes = list(client).await.ok()?;
    let label = output::label(&nodes, &id);
    let mut node = nodes.into_iter().find(|n| n.id == id)?;
    let subscriptions = sources(client, std::slice::from_ref(&node)).await;
    let source = source_name(&node, &source_names(&subscriptions));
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

pub(super) async fn source_labels(client: &Client) -> Result<Vec<String>, ErrorBody> {
    let nodes = list(client).await?;
    let subscriptions = sources(client, &nodes).await;
    let titles = source_names(&subscriptions);
    Ok(nodes.iter().map(|n| source_name(n, &titles)).collect())
}

fn source_names(
    subscriptions: &[SubscriptionView],
) -> HashMap<&tp_contract::model::SubscriptionId, String> {
    // The catalog uses the last populated record for each subscription ID.
    subscriptions
        .iter()
        .filter(|sub| sub.node_count > 0)
        .map(|sub| (&sub.id, output::subscription_name(sub)))
        .collect()
}

fn source_name(
    node: &NodeView,
    titles: &HashMap<&tp_contract::model::SubscriptionId, String>,
) -> String {
    match &node.source {
        Some(NodeSource::Subscription { id }) => titles
            .get(id)
            .cloned()
            .unwrap_or_else(|| "Subscription".into()),
        _ => "Standalone".into(),
    }
}

pub(super) fn status_json(
    view: &ConnectionView,
    portal: Option<&StatusPortal>,
    now: u64,
) -> serde_json::Value {
    use serde_json::json;
    let mut result = json!(view);
    if view.stage == Stage::Connected {
        result["duration_seconds"] = json!(view
            .connected_since_ms
            .map(|since| now.saturating_sub(since) / 1000));
    }
    if let Some(p) = portal {
        let field = match view.stage {
            Stage::Connected => "portal",
            Stage::Disconnected => "next_portal",
            _ => "target_portal",
        };
        result[field] = json!({
            "id": p.node.id, "name": p.node.name, "protocol": p.node.protocol,
            "source": p.source, "endpoint": p.node.endpoint,
        });
        if view.stage == Stage::Connected {
            result["latency_ms"] = json!(p.node.probe.as_ref().and_then(|sample| sample.ttfb_ms));
            result["latency_tested_at_ms"] =
                json!(p.node.probe.as_ref().map(|sample| sample.at_ms));
        }
    }
    result
}

#[derive(serde::Serialize)]
pub(super) struct PortalRow {
    #[serde(flatten)]
    pub node: NodeView,
    pub source_name: String,
    pub connected: Option<bool>,
    pub latency_ms: Option<u32>,
    pub latency_tested_at_ms: Option<u64>,
}

impl PortalRow {
    pub fn latency(&self) -> String {
        match (self.latency_ms, self.latency_tested_at_ms) {
            (Some(ms), _) => format!("{ms} ms"),
            (None, Some(_)) => "Failed".into(),
            _ => "—".into(),
        }
    }
}

pub(super) fn rows(
    nodes: Vec<NodeView>,
    subscriptions: &[SubscriptionView],
    samples: &HashMap<NodeId, ProbeResult>,
    view: Option<&ConnectionView>,
) -> Vec<PortalRow> {
    let names = source_names(subscriptions);
    nodes
        .into_iter()
        .map(|node| {
            let sample = samples.get(&node.id).or(node.probe.as_ref());
            PortalRow {
                connected: view.and_then(|v| {
                    if v.stage == Stage::Connected {
                        v.node_id.as_ref().map(|id| *id == node.id)
                    } else {
                        Some(false)
                    }
                }),
                latency_ms: sample.and_then(|s| s.ttfb_ms),
                latency_tested_at_ms: sample.map(|s| s.at_ms),
                source_name: source_name(&node, &names),
                node,
            }
        })
        .collect()
}

pub(super) async fn overview(client: &Client, nodes: Vec<NodeView>) -> Vec<PortalRow> {
    if nodes.is_empty() {
        return Vec::new();
    }
    let subscriptions = sources(client, &nodes).await;
    let samples = cached_probes(client, &nodes).await;
    let view = status(client).await.ok();
    rows(nodes, &subscriptions, &samples, view.as_ref())
}

pub(super) fn filter(rows: &mut Vec<PortalRow>, query: Option<&str>, filters: &PortalFilters) {
    let query = query.map(str::to_lowercase);
    let source = filters.source.as_deref().map(str::to_lowercase);
    rows.retain(|row| {
        filters
            .protocol
            .as_ref()
            .is_none_or(|p| row.node.protocol.eq_ignore_ascii_case(p))
            && source
                .as_ref()
                .is_none_or(|s| row.source_name.to_lowercase() == *s)
            && query.as_ref().is_none_or(|q| {
                row.node.name.to_lowercase().contains(q)
                    || row.source_name.to_lowercase().contains(q)
            })
    });
    match filters.sort {
        Some(PortalSort::Latency) => {
            rows.sort_by_key(|row| (row.latency_ms.is_none(), row.latency_ms))
        }
        Some(PortalSort::Name) => rows.sort_by_cached_key(|row| row.node.name.to_lowercase()),
        None => {}
    }
    if let Some(limit) = filters.limit {
        rows.truncate(limit as usize);
    }
}

async fn display(
    client: &Client,
    query: Option<&str>,
    filters: &PortalFilters,
    json: bool,
    verbose: bool,
) -> Result<(), ErrorBody> {
    let nodes = list(client).await?;
    let mut rows = overview(client, nodes).await;
    let empty_catalog = rows.is_empty();
    filter(&mut rows, query, filters);
    if json {
        print_json(&rows)?;
    } else if rows.is_empty() && !empty_catalog {
        println!("No matching portals.");
    } else {
        print!("{}", output::portal_list(&rows, verbose, output::columns()));
    }
    Ok(())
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
