//! Load and update the catalog and subscription records.
use crate::storage::{merge_imported, read_records, write_json, StoredNode};
use crate::{subs, DaemonConfig, Shared};
use std::path::Path;
use std::time::UNIX_EPOCH;
use tp_contract::error::{bad_request, not_found, ErrorBody, ErrorCode};
use tp_contract::model::{LogLevel, NodeId, NodeSource, NoticeSeverity, SubscriptionId};
use tp_contract::protocol::ShareTarget;
use tp_nodes::Catalog;

pub(super) async fn load(config: &DaemonConfig) -> (Catalog, Vec<subs::SubscriptionRecord>) {
    let mut catalog = Catalog::new();
    let mut subscriptions = load_at_startup(&config.subscriptions_path()).await;
    load_subscription(config, &mut subscriptions).await;
    // The first source wins duplicate node IDs. Keep the local file first in the
    // catalog without changing the order returned by ListSubscriptions.
    let local = subscriptions.iter().filter(|record| record.id == "local");
    let remote = subscriptions.iter().filter(|record| record.id != "local");
    for record in local.chain(remote) {
        restore_subscription(&mut catalog, record);
    }
    let manual = load_at_startup::<StoredNode>(&config.imported_nodes_path()).await;
    if !manual.is_empty() {
        catalog.replace_source(
            NodeSource::Manual,
            manual.into_iter().map(Into::into).collect(),
        );
    }

    (catalog, subscriptions)
}

// Keep other sources usable. Before adding to an empty list we retry the read under its lock.
async fn load_at_startup<T: serde::de::DeserializeOwned>(path: &Path) -> Vec<T> {
    read_records(path).await.unwrap_or_else(|error| {
        tracing::error!(%error, "Could not load saved portals");
        Vec::new()
    })
}

fn restore_subscription(catalog: &mut Catalog, record: &subs::SubscriptionRecord) {
    if !record.nodes.is_empty() {
        let source = NodeSource::Subscription {
            id: SubscriptionId::new(&record.id),
        };
        let nodes = record.nodes.iter().cloned().map(Into::into).collect();
        catalog.replace_source(source, nodes);
    }
}

#[derive(PartialEq, Eq)]
pub(super) enum PortalSource {
    Manual(NodeId),
    Subscription(SubscriptionId),
}

impl PortalSource {
    pub(super) fn for_node(id: &NodeId, source: &NodeSource) -> Self {
        match source {
            NodeSource::Manual => Self::Manual(id.clone()),
            NodeSource::Subscription { id } => Self::Subscription(id.clone()),
        }
    }
}

impl Shared {
    async fn report_skipped_profiles(&self, warning: Option<String>) {
        if let Some(message) = warning {
            self.emit_notice(NoticeSeverity::Warning, ErrorCode::Unsupported, message)
                .await;
        }
    }

    pub(crate) async fn outbound_spec(
        &self,
        id: &NodeId,
    ) -> Result<tp_xrayconf::OutboundSpec, ErrorBody> {
        self.catalog.lock().await.outbound_spec(id)
    }

    pub(super) async fn share_link(&self, target: ShareTarget) -> Result<String, ErrorBody> {
        match target {
            ShareTarget::Portal(id) => {
                // IDs can match across sources even when credentials differ.
                let node = self
                    .catalog
                    .lock()
                    .await
                    .parsed_nodes_from(&NodeSource::Manual)
                    .iter()
                    .find(|node| node.id == id)
                    .cloned()
                    .ok_or_else(|| not_found("Standalone portal not found"))?;
                tp_subs::share_link(&node)
            }
            ShareTarget::Subscription(id) => {
                let records = self.subscriptions.lock().await;
                let record = records
                    .iter()
                    .find(|record| record.id != "local" && record.id == id.as_str())
                    .ok_or_else(|| not_found("Remote subscription not found"))?;
                subs::validate_url(&record.url)
            }
        }
    }

    /// Parse pasted subscriptions or links, merge by node ID, write atomically and replace Manual
    /// entries.
    /// Manual import runs offline. Remote fetching uses add_subscription. Surface parse and I/O
    /// errors rather than treating failures as empty imports.
    pub(super) async fn import_nodes(&self, payload: String) -> Result<Vec<NodeId>, ErrorBody> {
        let parsed = tp_subs::parse(&payload)?;
        let mut catalog = self.catalog.lock().await;
        let existing = match catalog.parsed_nodes_from(&NodeSource::Manual) {
            [] => read_records(&self.config.imported_nodes_path()).await?,
            nodes => nodes.iter().map(StoredNode::from).collect(),
        };
        let (merged, ids) = merge_imported(existing, parsed.nodes);
        // Base64url IDs need two quotes and a comma each. Reserve 128 bytes for the
        // response envelope so an oversized reply cannot fail after the file is saved.
        let id_bytes: usize = ids.iter().map(|id| id.as_str().len() + 3).sum();
        if id_bytes + 128 > tp_contract::MAX_FRAME_BYTES as usize {
            return Err(bad_request(
                "Import too large. Paste fewer links at a time.",
            ));
        }
        let total = merged.len();
        self.save_manual_nodes(&mut catalog, merged)?;
        drop(catalog);
        self.report_skipped_profiles(parsed.warning).await;
        self.log_daemon(
            LogLevel::Info,
            format!(
                "Imported {} new nodes ({total} manual nodes total)",
                ids.len()
            ),
        )
        .await;
        Ok(ids)
    }

    fn save_manual_nodes(
        &self,
        catalog: &mut Catalog,
        nodes: Vec<StoredNode>,
    ) -> Result<(), ErrorBody> {
        write_json(&self.config.imported_nodes_path(), &nodes)?;
        catalog.replace_source(
            NodeSource::Manual,
            nodes.into_iter().map(Into::into).collect(),
        );
        Ok(())
    }

    /// Called by the session owner. Keep the same lock order as add, refresh and connect.
    pub(super) async fn delete(&self, target: PortalSource) -> Result<(), ErrorBody> {
        match &target {
            PortalSource::Manual(id) => {
                let mut catalog = self.catalog.lock().await;
                let manual = catalog.parsed_nodes_from(&NodeSource::Manual);
                let remaining: Vec<_> = manual
                    .iter()
                    .filter(|n| &n.id != id)
                    .map(StoredNode::from)
                    .collect();
                if remaining.len() == manual.len() {
                    return Err(not_found("Standalone portal not found"));
                }
                self.clear_selection_if_last_source(&catalog, &target)
                    .await?;
                self.save_manual_nodes(&mut catalog, remaining)?;
            }
            PortalSource::Subscription(id) => {
                if id.as_str() == "local" {
                    return Err(bad_request(
                        "File subscriptions are managed outside Teleport",
                    ));
                }
                let mut records = self.subscriptions.lock().await;
                let index = records
                    .iter()
                    .position(|record| record.id == id.as_str())
                    .ok_or_else(|| not_found("Subscription not found"))?;
                let mut remaining: Vec<_> = records.iter().collect();
                remaining.remove(index);
                let mut catalog = self.catalog.lock().await;
                self.clear_selection_if_last_source(&catalog, &target)
                    .await?;
                write_json(&self.config.subscriptions_path(), &remaining)?;
                records.remove(index);
                catalog.remove_source(&NodeSource::Subscription { id: id.clone() });
            }
        }
        Ok(())
    }

    // Clear the selection first. If the catalog write fails, the portal remains available
    // to select again. A successful deletion never leaves a dangling selection.
    async fn clear_selection_if_last_source(
        &self,
        catalog: &Catalog,
        target: &PortalSource,
    ) -> Result<(), ErrorBody> {
        let mut settings = self.settings.lock().await;
        let should_clear = settings.selected_node.as_ref().is_some_and(|id| {
            let mut entries = catalog.entries_for(id);
            let Some((source, _)) = entries.next() else {
                return false;
            };
            entries.next().is_none() && &PortalSource::for_node(id, source) == target
        });
        if should_clear {
            let mut next = settings.clone();
            next.selected_node = None;
            tp_settings::save(&self.config.settings_path(), &next)?;
            *settings = next;
        }
        Ok(())
    }

    /// Validate the URL, download and parse its body, persist, then update the catalog.
    /// Propagate InvalidRequest, Io and parser errors. Never persist an empty record on failure.
    pub(super) async fn add_subscription(
        &self,
        raw_url: String,
    ) -> Result<SubscriptionId, ErrorBody> {
        let url = subs::validate_url(&raw_url)?;
        let parsed = subs::fetch(&url).await?;
        let node_count = parsed.nodes.len();
        let id = SubscriptionId::new(uuid::Uuid::new_v4().to_string());
        let record = subs::SubscriptionRecord::fetched(&id, &url, &parsed);
        let path = self.config.subscriptions_path();
        {
            let mut records = self.subscriptions.lock().await;
            // The local file loads independently, even if subscriptions.json was unreadable.
            let mut saved = Vec::new();
            if records.iter().all(|r| r.id == "local") {
                saved = read_records::<subs::SubscriptionRecord>(&path).await?;
                saved.retain(|r| r.id != "local");
            }
            let mut catalog = self.catalog.lock().await;
            let next: Vec<_> = records.iter().chain(&saved).chain([&record]).collect();
            write_json(&path, &next)?;
            for previous in &saved {
                restore_subscription(&mut catalog, previous);
            }
            records.append(&mut saved);
            records.push(record);
            catalog.replace_source(NodeSource::Subscription { id: id.clone() }, parsed.nodes);
        }
        self.report_skipped_profiles(parsed.warning).await;
        self.log_daemon(
            LogLevel::Info,
            // Log only the host because subscription URLs can contain access tokens.
            format!(
                "Added subscription {} with {node_count} nodes",
                subs::redact_url(&url)
            ),
        )
        .await;
        Ok(id)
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
        let result = subs::fetch(&url).await;
        let path = self.config.subscriptions_path();
        let node_count;
        let warning;
        {
            let mut records = self.subscriptions.lock().await;
            let Some(index) = records.iter().position(|record| record.id == id.as_str()) else {
                return Err(not_found(format!("Subscription {id} does not exist")));
            };
            let parsed = match result {
                Ok(parsed) => parsed,
                Err(error) => {
                    let previous = records[index].last_error.replace(error.clone());
                    if let Err(save_error) = write_json(&path, records.as_slice()) {
                        records[index].last_error = previous;
                        return Err(save_error);
                    }
                    return Err(error);
                }
            };
            node_count = parsed.nodes.len();
            let refreshed = subs::SubscriptionRecord::fetched(&id, &url, &parsed);
            warning = parsed.warning;
            let mut next: Vec<_> = records.iter().collect();
            next[index] = &refreshed;
            let mut catalog = self.catalog.lock().await;
            write_json(&path, &next)?;
            records[index] = refreshed;
            catalog.replace_source(NodeSource::Subscription { id }, parsed.nodes);
        }
        self.report_skipped_profiles(warning).await;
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

    let body = match tokio::fs::read(&config.subscription_file).await {
        Ok(body) => body,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            subscriptions.push(subs::SubscriptionRecord {
                id,
                url,
                fetched_at_ms: None,
                announcement: None,
                profile_title: None,
                usage: None,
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
            if let Some(message) = parsed.warning {
                tracing::warn!("{message}");
            }
            let fetched_at_ms = file_mtime_ms(&config.subscription_file);
            subscriptions.push(subs::SubscriptionRecord {
                id,
                url,
                fetched_at_ms,
                announcement: parsed.announcement,
                profile_title: None,
                usage: parsed.usage,
                nodes: parsed.nodes.iter().map(StoredNode::from).collect(),
                last_error: None,
            });
        }
        Err(error) => {
            subscriptions.push(subs::SubscriptionRecord {
                id,
                url,
                fetched_at_ms: file_mtime_ms(&config.subscription_file),
                announcement: None,
                profile_title: None,
                usage: None,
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
