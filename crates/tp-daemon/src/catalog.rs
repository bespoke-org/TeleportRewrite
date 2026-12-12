//! Load and update the catalog and subscription records.
use crate::storage::{
    merge_imported, read_imported_nodes, save_imported_nodes, write_json, StoredNode,
};
use crate::{now_ms, subs, DaemonConfig, Shared};
use std::path::Path;
use std::time::UNIX_EPOCH;
use tp_contract::error::{bad_request, not_found, ErrorBody, ErrorCode};
use tp_contract::model::{LogLevel, NodeId, NodeSource, NodeView, SubscriptionId};
use tp_nodes::Catalog;

pub(super) async fn load(config: &DaemonConfig) -> (Catalog, Vec<subs::SubscriptionRecord>) {
    let mut catalog = Catalog::new();
    let mut subscriptions = subs::load(&config.subscriptions_path()).await;
    // 1. Reconcile the local record with the current --subscription-file. Remove any stale
    // record before reading the file again.
    load_subscription(config, &mut subscriptions).await;
    // 2. Load the persisted nodes for each reconciled subscription so startup can work offline.
    // The order matters. Loading nodes first would leave stale local nodes in the catalog if
    // the file is missing or fails to parse, even after the corresponding subscription
    // disappears.
    // The first source wins duplicate node IDs. Keep the local file first in the
    // catalog without changing the order returned by ListSubscriptions.
    let local = subscriptions.iter().filter(|record| record.id == "local");
    let remote = subscriptions.iter().filter(|record| record.id != "local");
    for record in local.chain(remote) {
        if record.nodes.is_empty() {
            continue;
        }
        let source = NodeSource::Subscription {
            id: SubscriptionId::new(record.id.clone()),
        };
        let nodes = record
            .nodes
            .iter()
            .cloned()
            .map(tp_subs::ParsedNode::from)
            .collect();
        catalog.replace_source(source, nodes);
    }
    load_imported_nodes_into(config, &mut catalog).await;

    (catalog, subscriptions)
}

impl Shared {
    pub(crate) async fn list_nodes(&self) -> Vec<NodeView> {
        self.catalog.lock().await.list()
    }

    pub(crate) async fn outbound_spec(
        &self,
        id: &NodeId,
    ) -> Result<tp_xrayconf::OutboundSpec, ErrorBody> {
        self.catalog.lock().await.outbound_spec(id)
    }

    /// Parse pasted subscriptions or links, merge by node ID, write atomically and replace Manual
    /// entries.
    /// Manual import runs offline. Remote fetching uses add_subscription. Surface parse and I/O
    /// errors rather than treating failures as empty imports.
    pub(super) async fn import_nodes(&self, payload: String) -> Result<(), ErrorBody> {
        let parsed = tp_subs::parse(&payload)?;
        // TODO: Serialize concurrent imports through read, merge, save and catalog replacement.
        let path = self.config.imported_nodes_path();
        let (merged, added) = merge_imported(read_imported_nodes(&path).await, parsed.nodes);
        save_imported_nodes(&path, &merged).await?;
        let total = merged.len();
        let nodes: Vec<tp_subs::ParsedNode> =
            merged.into_iter().map(tp_subs::ParsedNode::from).collect();
        self.catalog
            .lock()
            .await
            .replace_source(NodeSource::Manual, nodes);
        self.log_daemon(
            LogLevel::Info,
            format!("Imported {added} new nodes ({total} manual nodes total)"),
        )
        .await;
        Ok(())
    }

    /// Validate the URL, download and parse its body, persist, then update the catalog.
    /// Propagate InvalidRequest, Io and parser errors. Never persist an empty record on failure.
    pub(super) async fn add_subscription(&self, raw_url: String) -> Result<(), ErrorBody> {
        let url = subs::validate_url(&raw_url)?;
        let body = subs::fetch_body(&url).await?;
        let parsed = tp_subs::parse(&body)?;
        let node_count = parsed.nodes.len();
        let path = self.config.subscriptions_path();
        {
            let mut records = self.subscriptions.lock().await;
            let id = subs::next_id(records.as_slice());
            let mut next = records.clone();
            next.push(subs::SubscriptionRecord {
                id: id.clone(),
                url: url.clone(),
                fetched_at_ms: Some(now_ms()),
                nodes: parsed.nodes.iter().map(StoredNode::from).collect(),
                last_error: None,
            });
            write_json(&path, &next)?;
            *records = next;
            drop(records);
            self.catalog.lock().await.replace_source(
                NodeSource::Subscription {
                    id: SubscriptionId::new(id),
                },
                parsed.nodes,
            );
        }
        self.log_daemon(
            LogLevel::Info,
            // Log only the host because subscription URLs can contain access tokens.
            format!(
                "Added subscription {} with {node_count} nodes",
                subs::redact_url(&url)
            ),
        )
        .await;
        Ok(())
    }

    /// Fetch a subscription again and replace its nodes.
    /// Persist last_error for later inspection and report the failure to the caller immediately.
    pub(super) async fn refresh_subscription(&self, id: SubscriptionId) -> Result<(), ErrorBody> {
        if id.as_str() == "local" {
            return Err(bad_request(
                "Local file subscriptions reload from --subscription-file at startup and cannot be refreshed remotely",
            ));
        }
        // Release the lock after obtaining the URL. A fetch can take 20 seconds and must not block
        // ListSubscriptions.
        let url = {
            let records = self.subscriptions.lock().await;
            records
                .iter()
                .find(|record| record.id == id.as_str())
                .ok_or_else(|| not_found(format!("Subscription {id} does not exist")))?
                .url
                .clone()
        };
        let path = self.config.subscriptions_path();
        let body = match subs::fetch_body(&url).await {
            Ok(body) => body,
            Err(error) => return self.record_subscription_error(&path, &id, error).await,
        };
        let parsed = match tp_subs::parse(&body) {
            Ok(parsed) => parsed,
            Err(error) => return self.record_subscription_error(&path, &id, error).await,
        };
        let node_count = parsed.nodes.len();
        {
            let mut records = self.subscriptions.lock().await;
            let Some(index) = records.iter().position(|record| record.id == id.as_str()) else {
                return Err(not_found(format!("Subscription {id} does not exist")));
            };
            // Persist the cloned state before replacing the in-memory copy. If writing fails, the
            // catalog, disk and UI must keep the same previous state. add_subscription and
            // record_subscription_error use this ordering too.
            let mut next = records.clone();
            next[index].nodes = parsed.nodes.iter().map(StoredNode::from).collect();
            next[index].fetched_at_ms = Some(now_ms());
            next[index].last_error = None;
            // save is synchronous, writes a few KiB, and holds no lock across an await point.
            write_json(&path, &next)?;
            *records = next;
        }
        self.catalog
            .lock()
            .await
            .replace_source(NodeSource::Subscription { id: id.clone() }, parsed.nodes);
        self.log_daemon(
            LogLevel::Info,
            format!(
                "Refreshed subscription {} with {node_count} nodes",
                subs::redact_url(&url)
            ),
        )
        .await;
        Ok(())
    }

    /// Store last_error and return the same error to the caller.
    async fn record_subscription_error(
        &self,
        path: &Path,
        id: &SubscriptionId,
        error: ErrorBody,
    ) -> Result<(), ErrorBody> {
        {
            let mut records = self.subscriptions.lock().await;
            if let Some(index) = records.iter().position(|record| record.id == id.as_str()) {
                let mut next = records.clone();
                next[index].last_error = Some(error.clone());
                write_json(path, &next)?;
                *records = next;
            }
        }
        Err(error)
    }
}

/// Reload manual nodes on startup independently of subscription files.
async fn load_imported_nodes_into(config: &DaemonConfig, catalog: &mut Catalog) {
    let nodes: Vec<tp_subs::ParsedNode> = read_imported_nodes(&config.imported_nodes_path())
        .await
        .into_iter()
        .map(tp_subs::ParsedNode::from)
        .collect();
    if nodes.is_empty() {
        return;
    }
    tracing::info!(count = nodes.len(), "Loaded manually imported nodes");
    catalog.replace_source(NodeSource::Manual, nodes);
}

/// Read the local subscription file into the catalog.
/// On startup replace the previous local record with the current file, respecting edits and
/// deletion. Parse failures allow startup to proceed but appear in last_error and in the log.
async fn load_subscription(
    config: &DaemonConfig,
    subscriptions: &mut Vec<subs::SubscriptionRecord>,
) {
    let id = "local".to_string();
    let url = config.subscription_file.display().to_string();
    subscriptions.retain(|record| record.id != id);

    let body = match tokio::fs::read_to_string(&config.subscription_file).await {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            subscriptions.push(subs::SubscriptionRecord {
                id,
                url,
                fetched_at_ms: None,
                nodes: Vec::new(),
                last_error: Some(ErrorBody::new(
                    ErrorCode::Io,
                    format!("Could not read subscription file: {err}"),
                )),
            });
            return;
        }
    };

    match tp_subs::parse(&body) {
        Ok(parsed) => {
            let fetched_at_ms = file_mtime_ms(&config.subscription_file);
            subscriptions.push(subs::SubscriptionRecord {
                id,
                url,
                fetched_at_ms,
                nodes: parsed.nodes.iter().map(StoredNode::from).collect(),
                last_error: None,
            });
        }
        Err(error) => {
            subscriptions.push(subs::SubscriptionRecord {
                id,
                url,
                fetched_at_ms: file_mtime_ms(&config.subscription_file),
                nodes: Vec::new(),
                last_error: Some(error),
            });
        }
    }
}

fn file_mtime_ms(path: &Path) -> Option<u64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        modified
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1)
            .max(1),
    )
}
