//! Catalog of imported nodes and cached probes. The daemon stores the selected ID in settings.

mod providers;

use crate::storage::write_json;
use crate::subs::SubscriptionRecord;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use tp_contract::error::{conflict, not_found, ErrorBody};
use tp_contract::model::{NodeId, NodeSource, NodeView, ProbeResult, SubscriptionId};
use tp_subs::ParsedNode;
use tp_xrayconf::OutboundSpec;

#[derive(Default)]
pub(crate) struct Catalog {
    subscriptions: Vec<SubscriptionRecord>,
    pub(super) subscriptions_unreadable: bool,
    pub(super) manual_unreadable: bool,
    manual: Vec<ParsedNode>,
    // Sources gain precedence on first use, independently of display order.
    order: Vec<NodeSource>,
    probes: HashMap<NodeId, (u64, ProbeResult)>,
}

// Node IDs alone do not capture credentials and transport settings.
fn outbound_hash(node: &ParsedNode) -> u64 {
    let mut hash = DefaultHasher::new();
    node.outbound.hash(&mut hash);
    hash.finish()
}

impl Catalog {
    pub(crate) fn subscriptions(&self) -> &[SubscriptionRecord] {
        &self.subscriptions
    }

    pub(crate) fn manual(&self) -> &[ParsedNode] {
        &self.manual
    }

    fn ordered(&self) -> impl Iterator<Item = (&NodeSource, &[ParsedNode])> {
        // Join the two orders in one pass. A repeated saved ID historically
        // used the last nonempty record without discarding earlier rows on disk.
        let mut nodes = HashMap::new();
        for record in &self.subscriptions {
            if !record.nodes.is_empty() {
                nodes.insert(record.id.as_str(), record.nodes.as_slice());
            }
        }
        self.order.iter().filter_map(move |source| {
            let entries = match source {
                NodeSource::Manual => self.manual.as_slice(),
                NodeSource::Subscription { id } => *nodes.get(id.as_str())?,
            };
            Some((source, entries))
        })
    }

    pub(super) fn set_manual(&mut self, nodes: Vec<ParsedNode>) {
        self.manual_unreadable = false;
        self.manual = nodes;
        self.activate(NodeSource::Manual);
    }

    pub(super) fn add_subscription(&mut self, mut record: SubscriptionRecord) {
        record.index_policies();
        let id = SubscriptionId::new(&record.id);
        let empty = record.nodes.is_empty();
        self.subscriptions.push(record);
        if !empty {
            self.activate(NodeSource::Subscription { id });
        }
    }

    fn activate(&mut self, source: NodeSource) {
        if !self.order.contains(&source) {
            if matches!(&source, NodeSource::Subscription { id } if id.as_str() == "local") {
                self.order.insert(0, source);
            } else {
                self.order.push(source);
            }
        }
        self.prune_probes();
    }

    // Legacy files can contain repeated IDs. Never share, fetch or mutate an ambiguous row.
    pub(super) fn unique_index(&self, id: &SubscriptionId) -> Result<usize, ErrorBody> {
        let mut matches = self
            .subscriptions
            .iter()
            .enumerate()
            .filter(|(_, r)| r.id == id.as_str());
        let (index, _) = matches
            .next()
            .ok_or_else(|| not_found("Subscription not found"))?;
        if matches.next().is_some() {
            return Err(conflict(
                "Multiple subscriptions share this ID. Cannot select one safely.",
            ));
        }
        Ok(index)
    }

    pub(super) fn remove_subscription(
        &mut self,
        index: usize,
        path: &Path,
    ) -> Result<(), ErrorBody> {
        let mut remaining: Vec<_> = self.subscriptions.iter().collect();
        remaining.remove(index);
        write_json(path, &remaining)?;
        let removed = self.subscriptions.remove(index);
        self.order.retain(|source| !matches!(source, NodeSource::Subscription { id } if id.as_str() == removed.id));
        self.prune_probes();
        Ok(())
    }

    // Deletion during a fetch can expose a different URL under the same saved ID.
    pub(crate) fn refresh(
        &mut self,
        id: &SubscriptionId,
        url: &str,
        selected: Option<&NodeId>,
        mut parsed: tp_subs::Subscription,
        path: &Path,
    ) -> Result<(usize, Option<String>), ErrorBody> {
        let index = self.unique_index(id)?;
        if self.subscriptions[index].url != url {
            return Err(conflict("Subscription changed during refresh"));
        }
        if self.subscriptions[index].migrated {
            self.require_readable()?;
            tp_subs::require_explicit_security(&parsed)?;
            let others = self
                .subscriptions
                .iter()
                .filter(|r| r.id != id.as_str())
                .flat_map(|r| &r.nodes);
            self.check_migration(selected, &parsed.nodes, self.manual.iter().chain(others))?;
        }
        let current = &mut self.subscriptions[index];
        let mut warning = parsed.warning.take();
        let mut record = SubscriptionRecord::fetched(id, url, parsed);
        record.migrated = current.migrated;
        record.skipped_profiles = current.migrated && warning.is_some();
        if let Some(previous) = current.fetched_at_ms {
            record.fetched_at_ms = Some(
                record
                    .fetched_at_ms
                    .unwrap()
                    .max(previous.saturating_add(1)),
            );
        }
        record.index_policies();
        if current.approved_policy.is_some() {
            record.retain_approval(current);
            if record.approved_policy.is_none() {
                let message =
                    "Provider TCP rules changed. Review them before turning routing back on.";
                warning = Some(match warning {
                    Some(w) => format!("{w} {message}"),
                    None => message.into(),
                });
            }
        }
        let info = (record.nodes.len(), warning);
        let previous = std::mem::replace(current, record);
        if let Err(error) = write_json(path, &self.subscriptions) {
            self.subscriptions[index] = previous;
            return Err(error);
        }
        self.activate(NodeSource::Subscription { id: id.clone() });
        Ok(info)
    }

    /// Find every source containing this node, in catalog order.
    /// Connections require matching DNS policies. Deletion checks whether another copy remains.
    pub(crate) fn entries_for<'catalog, 'id>(
        &'catalog self,
        id: &'id NodeId,
    ) -> impl Iterator<Item = (&'catalog NodeSource, &'catalog ParsedNode)> + use<'catalog, 'id>
    {
        self.ordered().filter_map(move |(source, nodes)| {
            let node = nodes.iter().find(|node| &node.id == id)?;
            Some((source, node))
        })
    }

    /// Settings identify a portal by ID only. Source order can change at
    /// restart, so conflicting DNS policies cannot safely use first match.
    pub(crate) fn connection_entry(
        &self,
        id: &NodeId,
    ) -> Result<(&NodeSource, &ParsedNode), ErrorBody> {
        let mut entries = self.entries_for(id);
        let entry = entries
            .next()
            .ok_or_else(|| not_found("Portal not found"))?;
        for (_, other) in entries {
            if other.dns != entry.1.dns {
                return Err(conflict(
                    "This portal has conflicting DNS settings. Update or remove the duplicate before connecting.",
                ));
            }
        }
        entry.1.validate_dns()?;
        Ok(entry)
    }

    /// Filter by source before deduplicating IDs so shared portals remain manageable.
    pub(crate) fn list(&self, filter: Option<&NodeSource>) -> Vec<NodeView> {
        // Replace the redundant source with the smaller sharing hint so a list that
        // fit in one IPC frame before sharing still fits.
        let manual_only = filter == Some(&NodeSource::Manual);
        let mut seen = std::collections::HashSet::new();
        let mut views = Vec::new();
        for (key, nodes) in self.ordered() {
            if filter.is_some_and(|source| source != key) {
                continue;
            }
            for node in nodes {
                if !seen.insert(&node.id) {
                    continue;
                }
                views.push(NodeView {
                    id: node.id.clone(),
                    name: node.name.clone(),
                    protocol: node.protocol.clone(),
                    endpoint: node.endpoint.clone(),
                    source: (!manual_only).then(|| key.clone()),
                    shareable: manual_only && node.original_link.is_some(),
                    probe: None,
                });
            }
        }
        views
    }

    pub(crate) fn unique_nodes(&self) -> impl Iterator<Item = &ParsedNode> {
        let mut seen = std::collections::HashSet::new();
        self.ordered()
            .flat_map(|(_, nodes)| nodes)
            .filter(move |n| seen.insert(&n.id))
    }

    // The first source containing an ID can change on refresh or removal.
    fn prune_probes(&mut self) {
        if self.probes.is_empty() {
            return;
        }
        let mut old = std::mem::take(&mut self.probes);
        self.probes = self
            .unique_nodes()
            .filter_map(|node| {
                let (key, result) = old.remove(&node.id)?;
                (key == outbound_hash(node)).then(|| (node.id.clone(), (key, result)))
            })
            .collect();
    }

    pub(crate) fn probe(&self, id: &NodeId) -> Option<&ProbeResult> {
        self.probes.get(id).map(|(_, result)| result)
    }

    /// Ignore a late measurement if a refresh replaced the configuration mid-probe.
    pub(crate) fn record_probe(&mut self, spec: &OutboundSpec, result: &ProbeResult) -> bool {
        let Some(node) = self
            .get_parsed(&spec.node_id)
            .filter(|node| node.outbound == spec.outbound)
        else {
            return false;
        };
        self.probes
            .insert(spec.node_id.clone(), (outbound_hash(node), result.clone()));
        true
    }

    /// Borrow the first matching connection config in catalog order.
    pub(crate) fn get_parsed(&self, id: &NodeId) -> Option<&ParsedNode> {
        self.entries_for(id).next().map(|(_, node)| node)
    }

    /// Convert to the minimal shape used by tp-xrayconf. Return NotFound for a missing ID.
    pub(crate) fn outbound_spec(&self, id: &NodeId) -> Result<OutboundSpec, ErrorBody> {
        let node = self.get_parsed(id).ok_or_else(|| {
            not_found(format!(
                "Cannot generate configuration: node {id} is absent from the current catalog"
            ))
            .with_detail(serde_json::json!({ "node_id": id.as_str() }))
        })?;
        Ok(Self::outbound(node))
    }

    pub(crate) fn outbound(node: &ParsedNode) -> OutboundSpec {
        OutboundSpec {
            node_id: node.id.clone(),
            outbound: node.outbound.clone(),
            sniffing: node.sniffing.clone(),
            tcp_rules: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tp_contract::error::ErrorCode;

    fn subscription(id: &str, nodes: Vec<ParsedNode>) -> SubscriptionRecord {
        SubscriptionRecord {
            id: id.into(),
            nodes,
            ..Default::default()
        }
    }

    fn parsed(protocol: &str, host: &str, name: &str) -> ParsedNode {
        // Create fixtures with the real parser to match production data.
        let line =
            format!("{protocol}://uuid-{name}@{host}:443?encryption=none&security=none#{name}");
        tp_subs::parse_links(&line)
            .expect("build test node")
            .remove(0)
    }

    #[tokio::test]
    async fn duplicate_dns_conflict_survives_restart_until_refresh_agrees() {
        let config = crate::helper::tests::daemon_config("duplicate-dns");
        let mut profile = json!({"outbounds":[{"protocol":"trojan","settings":{"servers":[{"address":"portal.test","port":443}]}}]});
        let remote = tp_subs::parse(profile.to_string()).unwrap().nodes;
        profile["dns"] = json!({"servers":["https://one.test/a","https://two.test/b"]});
        let manual = tp_subs::parse(profile.to_string()).unwrap().nodes;
        let id = manual[0].id.clone();
        let policy = manual[0].dns.clone();
        let mut catalog = Catalog::default();
        catalog.set_manual(manual);
        catalog.add_subscription(subscription("remote", remote));
        write_json(&config.imported_nodes_path(), &catalog.manual()).unwrap();
        let path = config.subscriptions_path();
        write_json(&path, &catalog.subscriptions()).unwrap();
        assert_eq!(
            catalog.connection_entry(&id).unwrap_err().code,
            ErrorCode::Conflict
        );
        let (mut fresh, _) = crate::catalog::load(&config).await;
        assert_eq!(
            fresh.connection_entry(&id).unwrap_err().code,
            ErrorCode::Conflict
        );
        let remote = SubscriptionId::new("remote");
        for matches in [false, true] {
            profile["dns"]["servers"].as_array_mut().unwrap().reverse();
            fresh
                .refresh(
                    &remote,
                    "",
                    None,
                    tp_subs::parse(profile.to_string()).unwrap(),
                    &path,
                )
                .unwrap();
            assert_eq!(fresh.connection_entry(&id).is_ok(), matches);
        }
        let (again, _) = crate::catalog::load(&config).await;
        assert_eq!(again.connection_entry(&id).unwrap().1.dns, policy);
        std::fs::remove_dir_all(config.state_dir).unwrap();
    }

    #[test]
    fn refresh_discards_obsolete_probes_even_with_the_same_id() {
        let mut catalog = Catalog::default();
        let mut node = parsed("vless", "example.test", "test");
        catalog.set_manual(vec![node.clone()]);
        let spec = catalog.outbound_spec(&node.id).unwrap();
        let result = ProbeResult::measured(node.id.clone(), 42, 1);
        assert!(catalog.record_probe(&spec, &result));
        catalog.set_manual(vec![node.clone()]);
        assert_eq!(catalog.probe(&spec.node_id), Some(&result));
        node.outbound["settings"] = json!({});
        catalog.set_manual(vec![node]);
        assert!(!catalog.record_probe(&spec, &result));
        assert!(catalog.probe(&spec.node_id).is_none());
    }

    #[test]
    fn probe_follows_the_first_source_for_a_shared_id() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut catalog = Catalog::default();
        let node = parsed("vless", "example.test", "shared");
        catalog.add_subscription(subscription(
            "first",
            vec![parsed("vless", "other.example", "other")],
        ));
        catalog.add_subscription(subscription("second", vec![node.clone()]));
        let spec = catalog.outbound_spec(&node.id).unwrap();
        let result = ProbeResult::measured(node.id.clone(), 42, 1);
        assert!(catalog.record_probe(&spec, &result));
        let changed =
            tp_subs::parse("vless://other@example.test:443?encryption=none&security=none#shared");
        catalog
            .refresh(
                &SubscriptionId::new("first"),
                "",
                None,
                changed.unwrap(),
                &path,
            )
            .unwrap();
        assert!(catalog.probe(&node.id).is_none());
        assert!(!catalog.record_probe(&spec, &result));
        let current = catalog.outbound_spec(&node.id).unwrap();
        assert!(catalog.record_probe(&current, &result));
        catalog.remove_subscription(1, &path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(catalog.probe(&node.id), Some(&result));
    }

    #[test]
    fn failed_save_or_late_refresh_cannot_replace_the_active_source() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut catalog = Catalog::default();
        let node = parsed("vless", "example.test", "shared");
        let id = SubscriptionId::new("first");
        catalog.add_subscription(subscription("first", vec![node.clone()]));
        catalog.add_subscription(subscription("second", vec![node.clone()]));
        let spec = catalog.outbound_spec(&node.id).unwrap();
        let result = ProbeResult::measured(node.id.clone(), 10, 1);
        assert!(catalog.record_probe(&spec, &result));
        let replacement = || tp_subs::parse("trojan://fake@new.example:443#NEW");
        let error = catalog
            .refresh(
                &id,
                "https://changed.example",
                None,
                replacement().unwrap(),
                &path,
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        let missing = path.join("subscriptions.json");
        let error = catalog
            .refresh(&id, "", None, replacement().unwrap(), &missing)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        assert_eq!(catalog.get_parsed(&node.id), Some(&node));
        assert_eq!(catalog.probe(&node.id), Some(&result));
        let error = catalog
            .remove_subscription(0, &path.join("subscriptions.json"))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        assert_eq!(catalog.subscriptions()[0].id, "first");
        assert_eq!(catalog.subscriptions()[1].id, "second");
        assert_eq!(catalog.list(None)[0].source, Some(sub_source("first")));
        assert_eq!(catalog.probe(&node.id), Some(&result));

        catalog.remove_subscription(0, &path).unwrap();
        let error = catalog
            .refresh(&id, "", None, replacement().unwrap(), &path)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(catalog.list(None)[0].source, Some(sub_source("second")));
        std::fs::remove_file(path).unwrap();
    }

    fn sub_source(id: &str) -> NodeSource {
        NodeSource::Subscription {
            id: SubscriptionId::new(id),
        }
    }

    #[test]
    fn duplicate_saved_subscription_ids_use_the_last_nonempty_record() {
        let first = parsed("vless", "first.example", "first");
        let last = parsed("vless", "last.example", "last");
        let mut catalog = Catalog::default();
        catalog.add_subscription(subscription("same", vec![first]));
        catalog.add_subscription(subscription("same", vec![last.clone()]));
        catalog.add_subscription(subscription("same", vec![]));
        assert_eq!(catalog.unique_nodes().collect::<Vec<_>>(), [&last]);
        assert_eq!(catalog.subscriptions().len(), 3);
        assert_eq!(
            catalog
                .unique_index(&SubscriptionId::new("same"))
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
    }

    #[test]
    fn first_successful_refresh_joins_after_manual_without_reordering_the_saved_list() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut catalog = Catalog::default();
        let node = parsed("vless", "example.test", "shared");
        catalog.add_subscription(subscription("empty", vec![]));
        catalog.add_subscription(subscription("remote", vec![node.clone()]));
        catalog.add_subscription(subscription("local", vec![node.clone()]));
        catalog.set_manual(vec![node.clone()]);
        let fetched =
            tp_subs::parse("vless://other@example.test:443?encryption=none&security=none#shared");
        catalog
            .refresh(
                &SubscriptionId::new("empty"),
                "",
                None,
                fetched.unwrap(),
                &path,
            )
            .unwrap();
        let sources: Vec<_> = catalog
            .entries_for(&node.id)
            .map(|(s, _)| s.clone())
            .collect();
        assert_eq!(
            sources,
            [
                sub_source("local"),
                sub_source("remote"),
                NodeSource::Manual,
                sub_source("empty")
            ]
        );
        let saved: Vec<SubscriptionRecord> =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved, catalog.subscriptions());
        assert_eq!(saved[0].id, "empty");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn replace_and_list_keeps_source_attribution() {
        let mut catalog = Catalog::default();
        catalog.add_subscription(subscription(
            "s1",
            vec![parsed("vless", "a.example.com", "A")],
        ));
        catalog.set_manual(vec![parsed("trojan", "b.example.com", "B")]);

        let views = catalog.list(None);
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].source, Some(sub_source("s1")));
        assert_eq!(
            views[0].probe, None,
            "the catalog does not produce latency measurements"
        );
        assert_eq!(views[1].source, Some(NodeSource::Manual));
    }

    #[test]
    fn filters_sources_before_deduplicating_nodes() {
        let mut catalog = Catalog::default();
        let node = parsed("vless", "a.example.com", "A");
        catalog.add_subscription(subscription("s1", vec![node.clone()]));
        catalog.set_manual(vec![node]);
        let all = catalog.list(None);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].source, Some(sub_source("s1")));
        assert_eq!(catalog.list(Some(&sub_source("s1"))), all);
        assert!(catalog.list(Some(&sub_source("missing"))).is_empty());
        let manual = catalog.list(Some(&NodeSource::Manual));
        assert_eq!(manual.len(), 1);
        assert_eq!(manual[0].id, all[0].id);
        assert_eq!(manual[0].source, None);
    }

    #[test]
    fn outbound_spec_rejects_a_node_removed_by_refresh() {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut catalog = Catalog::default();
        let old = parsed("vless", "old.example.com", "OLD");
        catalog.add_subscription(subscription("s1", vec![old.clone()]));
        assert!(catalog.outbound_spec(&old.id).is_ok());

        let changed = tp_subs::parse("trojan://fake@new.example:443#NEW");
        catalog
            .refresh(
                &SubscriptionId::new("s1"),
                "",
                None,
                changed.unwrap(),
                &path,
            )
            .unwrap();
        std::fs::remove_file(path).unwrap();
        let error = catalog.outbound_spec(&old.id).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn outbound_spec_carries_node_id_and_content_without_tag() {
        let mut catalog = Catalog::default();
        let node = parsed("vless", "a.example.com", "A");
        catalog.add_subscription(subscription("s1", vec![node.clone()]));
        let spec = catalog
            .outbound_spec(&node.id)
            .expect("convert to OutboundSpec");
        assert_eq!(spec.node_id, node.id);
        assert_eq!(spec.outbound["protocol"], json!("vless"));
        assert!(
            spec.outbound.get("tag").is_none(),
            "tp-xrayconf supplies the tag"
        );
    }
}
