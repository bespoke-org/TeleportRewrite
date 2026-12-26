//! Load and update the catalog and subscription records.

mod nodes;

use crate::storage::{merge_imported, read_records, write_json};
use crate::subs::SubscriptionRecord;
use crate::{subs, DaemonConfig, Shared};
pub(super) use nodes::Catalog;
use std::path::Path;
use tp_contract::error::{bad_request, not_found, ErrorBody, ErrorCode};
use tp_contract::model::{timestamp_ms, LogLevel, NodeId, NoticeSeverity, SubscriptionId};
use tp_contract::protocol::PortalTarget;
use tp_subs::ParsedNode;

pub(super) async fn load(config: &DaemonConfig) -> (Catalog, Option<&'static str>) {
    let mut catalog = Catalog::default();
    let subscriptions = load_at_startup(&config.subscriptions_path()).await;
    catalog.subscriptions_unreadable = subscriptions.is_none();
    let mut subscriptions = subscriptions.unwrap_or_default();
    let warning = load_subscription(config, &mut subscriptions).await;
    for record in subscriptions {
        catalog.add_subscription(record);
    }
    let manual = load_at_startup(&config.imported_nodes_path())
        .await
        .unwrap_or_default();
    if !manual.is_empty() {
        catalog.set_manual(manual);
    }
    (catalog, warning)
}

// Keep other sources usable. Before adding to an empty list we retry the read under its lock.
async fn load_at_startup<T: serde::de::DeserializeOwned>(path: &Path) -> Option<Vec<T>> {
    read_records(path)
        .await
        .inspect_err(|error| {
            tracing::error!(%error, "Could not load saved portals");
        })
        .ok()
}

impl Shared {
    async fn report_skipped_profiles(&self, warning: Option<&str>) {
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

    pub(super) async fn share_link(&self, target: PortalTarget) -> Result<String, ErrorBody> {
        let catalog = self.catalog.lock().await;
        match target {
            // IDs can match across sources even when credentials differ.
            PortalTarget::Portal(id) => catalog
                .manual()
                .iter()
                .find(|node| node.id == id)
                .and_then(|node| node.original_link.clone())
                .ok_or_else(|| not_found("No saved link for this standalone portal")),
            PortalTarget::Subscription(id) => {
                if id.as_str() == "local" {
                    return Err(not_found("Remote subscription not found"));
                }
                let record = &catalog.subscriptions()[catalog.unique_index(&id)?];
                subs::validate_url(&record.url)
            }
        }
    }

    /// Parse pasted subscriptions or links, merge by node ID, write atomically and replace Manual
    /// entries.
    /// Manual import runs offline. Remote fetching uses add_subscription. Surface parse and I/O
    /// errors rather than treating failures as empty imports.
    pub(super) async fn import_nodes(
        &self,
        payload: String,
    ) -> Result<(Vec<NodeId>, Option<String>), ErrorBody> {
        let parsed = tp_subs::parse(&payload)?;
        let mut catalog = self.catalog.lock().await;
        let existing = match catalog.manual() {
            [] => read_records(&self.config.imported_nodes_path()).await?,
            nodes => nodes.to_vec(),
        };
        let (merged, ids) = merge_imported(existing, parsed.nodes)?;
        // Base64url IDs need two quotes and a comma each. Reserve 128 bytes for the
        // response envelope so an oversized reply cannot fail after the file is saved.
        let id_bytes: usize = ids.iter().map(|id| id.as_str().len() + 3).sum();
        let warning_bytes = parsed.warning.as_ref().map_or(0, |w| w.len() + 16);
        if id_bytes + warning_bytes + 128 > tp_contract::MAX_FRAME_BYTES as usize {
            return Err(bad_request(
                "Import too large. Paste fewer links at a time.",
            ));
        }
        let total = merged.len();
        self.save_manual_nodes(&mut catalog, merged)?;
        drop(catalog);
        self.report_skipped_profiles(parsed.warning.as_deref())
            .await;
        self.log_daemon(
            LogLevel::Info,
            format!(
                "Imported {} new nodes ({total} manual nodes total)",
                ids.len()
            ),
        )
        .await;
        Ok((ids, parsed.warning))
    }

    fn save_manual_nodes(
        &self,
        catalog: &mut Catalog,
        nodes: Vec<ParsedNode>,
    ) -> Result<(), ErrorBody> {
        write_json(&self.config.imported_nodes_path(), &nodes)?;
        catalog.set_manual(nodes);
        Ok(())
    }

    /// The session owner locks the catalog before settings, as in patch_settings.
    pub(super) async fn delete(&self, target: PortalTarget) -> Result<(), ErrorBody> {
        let mut catalog = self.catalog.lock().await;
        match &target {
            PortalTarget::Portal(id) => {
                let manual = catalog.manual();
                let remaining: Vec<_> = manual.iter().filter(|n| &n.id != id).cloned().collect();
                if remaining.len() == manual.len() {
                    return Err(not_found("Standalone portal not found"));
                }
                self.clear_selection_if_last_source(&catalog, &target)
                    .await?;
                self.save_manual_nodes(&mut catalog, remaining)?;
            }
            PortalTarget::Subscription(id) => {
                if id.as_str() == "local" {
                    return Err(bad_request(
                        "File subscriptions are managed outside Teleport",
                    ));
                }
                let index = catalog.unique_index(id)?;
                self.clear_selection_if_last_source(&catalog, &target)
                    .await?;
                catalog.remove_subscription(index, &self.config.subscriptions_path())?;
            }
        }
        Ok(())
    }

    // Clear the selection first. If the catalog write fails, the portal remains available
    // to select again. A successful deletion never leaves a dangling selection.
    async fn clear_selection_if_last_source(
        &self,
        catalog: &Catalog,
        target: &PortalTarget,
    ) -> Result<(), ErrorBody> {
        let mut settings = self.settings.lock().await;
        let should_clear = settings.selected_node.as_ref().is_some_and(|id| {
            let mut entries = catalog.entries_for(id);
            let Some((source, _)) = entries.next() else {
                return false;
            };
            entries.next().is_none() && &PortalTarget::for_node(id, source) == target
        });
        if should_clear {
            self.update_settings(&mut settings, |settings| {
                settings.selected_node = None;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Validate the URL, download and parse its body, persist, then update the catalog.
    /// Propagate InvalidRequest, Io and parser errors. Never persist an empty record on failure.
    pub(super) async fn add_subscription(
        &self,
        raw_url: String,
    ) -> Result<(SubscriptionId, Option<String>), ErrorBody> {
        let url = subs::validate_url(&raw_url)?;
        let mut parsed = subs::fetch(&url).await?;
        let node_count = parsed.nodes.len();
        let id = SubscriptionId::new(uuid::Uuid::new_v4().to_string());
        let warning = parsed.warning.take();
        let record = SubscriptionRecord::fetched(&id, &url, parsed);
        let path = self.config.subscriptions_path();
        {
            let mut catalog = self.catalog.lock().await;
            // Retry an unreadable saved file before appending, even if the local file loaded.
            let mut saved = Vec::new();
            if catalog.subscriptions().iter().all(|r| r.id == "local") {
                saved = read_records::<SubscriptionRecord>(&path).await?;
                saved.retain(|r| r.id != "local");
                // A retry can restore a global approval, unlike a fresh import.
                // Startup publishes Connecting before taking this catalog lock.
                if saved.iter().any(|r| r.approved_policy.is_some())
                    && self.bus.connection().stage != tp_contract::model::Stage::Disconnected
                {
                    return Err(tp_contract::error::conflict(
                        "Saved routing rules became available again. Disconnect before retrying the import.",
                    ));
                }
            }
            saved.push(record);
            let next: Vec<_> = catalog.subscriptions().iter().chain(&saved).collect();
            write_json(&path, &next)?;
            for record in saved {
                catalog.add_subscription(record);
            }
            catalog.subscriptions_unreadable = false;
        }
        self.report_skipped_profiles(warning.as_deref()).await;
        self.log_daemon(
            LogLevel::Info,
            // Log only the host because subscription URLs can contain access tokens.
            format!(
                "Added subscription {} with {node_count} nodes",
                subs::redact_url(&url)
            ),
        )
        .await;
        Ok((id, warning))
    }

    /// Keep network I/O out of the session owner. Only the commit can change live routing.
    pub(super) async fn fetch_refresh(
        &self,
        id: &SubscriptionId,
    ) -> Result<(String, tp_subs::Subscription), ErrorBody> {
        if id.as_str() == "local" {
            return Err(bad_request(
                "Local file subscriptions reload from --subscription-file at startup and cannot be refreshed remotely",
            ));
        }
        // Release the lock after obtaining the URL. A fetch can take 20 seconds and must not block
        // ListSubscriptions.
        let url = {
            let catalog = self.catalog.lock().await;
            catalog.subscriptions()[catalog.unique_index(id)?]
                .url
                .clone()
        };
        let parsed = subs::fetch(&url).await?;
        Ok((url, parsed))
    }

    pub(super) async fn commit_refresh(
        &self,
        id: SubscriptionId,
        url: String,
        parsed: tp_subs::Subscription,
    ) -> Result<Option<String>, ErrorBody> {
        let (node_count, warning) = self.catalog.lock().await.refresh(
            &id,
            &url,
            parsed,
            &self.config.subscriptions_path(),
        )?;
        self.report_skipped_profiles(warning.as_deref()).await;
        self.log_daemon(
            LogLevel::Info,
            format!(
                "Refreshed subscription {} with {node_count} nodes",
                subs::redact_url(&url)
            ),
        )
        .await;
        Ok(warning)
    }
}

/// Read the local subscription file into the catalog.
/// On startup replace the previous local record with the current file, respecting edits and
/// deletion. A malformed local file must not block startup or replace other subscriptions.
async fn load_subscription(
    config: &DaemonConfig,
    subscriptions: &mut Vec<SubscriptionRecord>,
) -> Option<&'static str> {
    subscriptions.retain(|record| record.id != "local");
    let path = &config.subscription_file;
    let mut record = SubscriptionRecord {
        id: "local".into(),
        url: path.display().to_string(),
        ..Default::default()
    };
    // Keep file contents, parser diagnostics and paths out of the shared log.
    let warning = match tokio::fs::read(path).await {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => Some("Could not read the local subscription file. Check its permissions."),
        Ok(body) => match tp_subs::parse(&body) {
            Ok(parsed) => {
                record.fetched_at_ms = file_mtime_ms(path);
                if let Some(message) = parsed.warning {
                    tracing::warn!("{message}");
                }
                record.announcement = parsed.announcement;
                record.usage = parsed.usage;
                record.nodes = parsed.nodes;
                None
            }
            Err(_) => Some("Could not parse the local subscription file. Check its format."),
        },
    };
    subscriptions.push(record);
    warning
}

fn file_mtime_ms(path: &Path) -> Option<u64> {
    Some(timestamp_ms(std::fs::metadata(path).ok()?.modified().ok()?))
}
