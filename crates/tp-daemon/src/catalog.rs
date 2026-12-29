//! Load and update the catalog and subscription records.

mod nodes;
#[cfg(test)]
mod tests;

use crate::storage::{merge_imported, read_records, write_json};
use crate::subs::SubscriptionRecord;
use crate::{subs, DaemonConfig, Shared};
pub(super) use nodes::Catalog;
use std::collections::HashMap;
use std::path::Path;
use tp_contract::error::{bad_request, conflict, not_found, ErrorBody, ErrorCode};
use tp_contract::model::{timestamp_ms, LogLevel, NodeId, NoticeSeverity, SubscriptionId};
use tp_contract::protocol::{PortalTarget, Response};
use tp_subs::ParsedNode;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ImportMode {
    Normal,
    Setup,
    Migration,
}

impl ImportMode {
    fn validate(
        &self,
        result: Result<tp_subs::Subscription, ErrorBody>,
    ) -> Result<tp_subs::Subscription, ErrorBody> {
        if *self == Self::Normal {
            return result;
        }
        // Parser details and curl diagnostics can include provider data.
        let parsed =
            result.map_err(|error| ErrorBody::new(error.code, "Could not import this item."))?;
        // Pasted links use the same transport defaults as Settings. Only migration
        // must guard against interpreting a legacy configuration differently.
        if *self == Self::Migration {
            tp_subs::require_explicit_security(&parsed)?;
        }
        Ok(parsed)
    }
}

pub(super) async fn load(config: &DaemonConfig) -> (Catalog, Option<&'static str>) {
    let mut catalog = Catalog::default();
    let subscriptions = load_at_startup(&config.subscriptions_path()).await;
    catalog.subscriptions_unreadable = subscriptions.is_none();
    let mut subscriptions = subscriptions.unwrap_or_default();
    let warning = load_subscription(config, &mut subscriptions).await;
    for record in subscriptions {
        catalog.add_subscription(record);
    }
    let manual = load_at_startup(&config.imported_nodes_path()).await;
    catalog.manual_unreadable = manual.is_none();
    let manual = manual.unwrap_or_default();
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

impl Catalog {
    fn require_readable(&self) -> Result<(), ErrorBody> {
        if self.subscriptions_unreadable || self.manual_unreadable {
            return Err(ErrorBody::new(
                ErrorCode::Io,
                "Could not verify saved portals. Restore the files and restart the daemon.",
            ));
        }
        Ok(())
    }

    // IDs omit credentials and transport. Source priority can change on restart, so check
    // every copy, including duplicates hidden by the picker. Call with the catalog locked.
    fn check_import<'a>(
        &self,
        selected: Option<&NodeId>,
        incoming: &[ParsedNode],
        mut saved: impl Iterator<Item = &'a ParsedNode>,
    ) -> Result<(), ErrorBody> {
        let by_id: HashMap<_, _> = incoming.iter().map(|n| (&n.id, n)).collect();
        if selected.is_some_and(|id| by_id.contains_key(id) && self.get_parsed(id).is_none()) {
            return Err(conflict(
                "Choose another portal before importing the missing selection.",
            ));
        }
        let mismatched = |node: &ParsedNode| {
            by_id.get(&node.id).is_some_and(|other| {
                node.outbound != other.outbound
                    || node.sniffing != other.sniffing
                    || node.dns != other.dns
                    || node.tcp_rules != other.tcp_rules
            })
        };
        if saved.any(mismatched) || incoming.iter().any(mismatched) {
            return Err(conflict(
                "Portals with the same ID have different connection settings.",
            ));
        }
        Ok(())
    }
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
        mode: ImportMode,
    ) -> Result<Response, ErrorBody> {
        let parsed = mode.validate(tp_subs::parse(&payload))?;
        // Flattened links can parse as one, with a second credential in the display name.
        if mode == ImportMode::Setup
            && (payload.matches("://").count() != 1
                || !matches!(&parsed.nodes[..], [node] if node.original_link.as_deref() == Some(payload.trim())))
        {
            return Err(bad_request("Expected one portal link."));
        }
        let mut catalog = self.catalog.lock().await;
        let existing = match catalog.manual() {
            [] => read_records(&self.config.imported_nodes_path()).await?,
            nodes => nodes.to_vec(),
        };
        if mode != ImportMode::Normal {
            catalog.require_readable()?;
            let subscriptions = catalog.subscriptions().iter().flat_map(|r| &r.nodes);
            catalog.check_import(
                self.settings.lock().await.selected_node.as_ref(),
                &parsed.nodes,
                existing.iter().chain(subscriptions),
            )?;
        }
        let (merged, ids) = merge_imported(existing, parsed.nodes)?;
        if mode != ImportMode::Normal && ids.is_empty() {
            return Ok(Response::NodesImported {
                ids,
                warning: parsed.warning,
            });
        }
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
        Ok(Response::NodesImported {
            ids,
            warning: parsed.warning,
        })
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
    pub(super) fn delete(
        &self,
        catalog: &mut Catalog,
        settings: &mut tp_settings::Settings,
        target: PortalTarget,
    ) -> Result<(), ErrorBody> {
        match &target {
            PortalTarget::Portal(id) => {
                let manual = catalog.manual();
                let remaining: Vec<_> = manual.iter().filter(|n| &n.id != id).cloned().collect();
                if remaining.len() == manual.len() {
                    return Err(not_found("Standalone portal not found"));
                }
                self.clear_selection_if_last_source(catalog, settings, &target)?;
                self.save_manual_nodes(catalog, remaining)?;
            }
            PortalTarget::Subscription(id) => {
                if id.as_str() == "local" {
                    return Err(bad_request(
                        "File subscriptions are managed outside Teleport",
                    ));
                }
                let index = catalog.unique_index(id)?;
                self.clear_selection_if_last_source(catalog, settings, &target)?;
                catalog.remove_subscription(index, &self.config.subscriptions_path())?;
            }
        }
        Ok(())
    }

    // Clear the selection first. If the catalog write fails, the portal remains available
    // to select again. A successful deletion never leaves a dangling selection.
    fn clear_selection_if_last_source(
        &self,
        catalog: &Catalog,
        settings: &mut tp_settings::Settings,
        target: &PortalTarget,
    ) -> Result<(), ErrorBody> {
        let should_clear = settings.selected_node.as_ref().is_some_and(|id| {
            let mut entries = catalog.entries_for(id);
            let Some((source, _)) = entries.next() else {
                return false;
            };
            entries.next().is_none() && &PortalTarget::for_node(id, source) == target
        });
        if should_clear {
            self.update_settings(settings, |settings| {
                settings.selected_node = None;
                Ok(())
            })?;
        }
        Ok(())
    }

    // Retry an unreadable saved file before appending, even if the local file loaded.
    async fn restore_subscriptions(
        &self,
        catalog: &Catalog,
        path: &Path,
    ) -> Result<Vec<SubscriptionRecord>, ErrorBody> {
        if catalog.subscriptions().iter().any(|r| r.id != "local") {
            return Ok(Vec::new());
        }
        let mut saved = read_records::<SubscriptionRecord>(path).await?;
        saved.retain(|r| r.id != "local");
        // A retry can restore a global approval, unlike a fresh import.
        // Startup publishes Connecting before taking this catalog lock.
        if saved.iter().any(|r| r.approved_policy.is_some())
            && self.bus.connection().stage != tp_contract::model::Stage::Disconnected
        {
            return Err(conflict(
                "Saved routing rules became available again. Disconnect before retrying the import.",
            ));
        }
        Ok(saved)
    }

    pub(super) async fn add_subscription(
        &self,
        raw_url: String,
        mode: ImportMode,
        fetch: impl AsyncFnOnce(&str) -> Result<tp_subs::Subscription, ErrorBody>,
    ) -> Result<Response, ErrorBody> {
        let url = subs::validate_url(&raw_url)?;
        // Do not send a second pasted credential as part of a subscription URL.
        if mode == ImportMode::Setup
            && (url.matches("://").count() != 1
                || url.chars().any(|c| c.is_whitespace() || c.is_control()))
        {
            return Err(bad_request("Expected one subscription URL."));
        }
        let duplicate = |r: &SubscriptionRecord| {
            (r.id != "local" && r.url.trim() == url).then(|| Response::SubscriptionAlreadyPresent {
                warning: r.skipped_profiles.then(|| {
                    "Some profiles were skipped. Refresh the subscription and try again.".into()
                }),
            })
        };
        if mode != ImportMode::Normal {
            let catalog = self.catalog.lock().await;
            catalog.require_readable()?;
            if let Some(reply) = catalog.subscriptions().iter().find_map(duplicate) {
                return Ok(reply);
            }
        }
        let mut parsed = mode.validate(fetch(&url).await)?;
        let node_count = parsed.nodes.len();
        let id = SubscriptionId::new(uuid::Uuid::new_v4().to_string());
        let warning = parsed.warning.take();
        let mut record = SubscriptionRecord::fetched(&id, &url, parsed);
        record.migrated = mode == ImportMode::Migration;
        record.skipped_profiles = warning.is_some();
        let path = self.config.subscriptions_path();
        {
            let mut catalog = self.catalog.lock().await;
            let mut saved = self.restore_subscriptions(&catalog, &path).await?;
            // Another request may have committed while the fetch ran without the lock.
            if mode != ImportMode::Normal {
                let subscriptions = catalog.subscriptions().iter().chain(&saved);
                if let Some(reply) = subscriptions.clone().find_map(duplicate) {
                    return Ok(reply);
                }
                let nodes = catalog
                    .manual()
                    .iter()
                    .chain(subscriptions.flat_map(|r| &r.nodes));
                catalog.check_import(
                    self.settings.lock().await.selected_node.as_ref(),
                    &record.nodes,
                    nodes,
                )?;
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
            match mode {
                ImportMode::Normal => format!(
                    "Added subscription {} with {node_count} nodes",
                    subs::redact_url(&url)
                ),
                ImportMode::Setup | ImportMode::Migration => {
                    format!("Imported subscription with {node_count} nodes")
                }
            },
        )
        .await;
        Ok(Response::SubscriptionAdded { id, warning })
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

    pub(super) async fn report_refresh(&self, url: &str, node_count: usize, warning: Option<&str>) {
        self.report_skipped_profiles(warning).await;
        self.log_daemon(
            LogLevel::Info,
            format!(
                "Refreshed subscription {} with {node_count} nodes",
                subs::redact_url(url)
            ),
        )
        .await;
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
