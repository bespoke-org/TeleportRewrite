//! Catalog of imported nodes and cached probes. The daemon stores the selected ID in settings.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use tp_contract::error::{not_found, ErrorBody};
use tp_contract::model::{
    NodeId, NodeSource, NodeView, ProbeResult, SubscriptionId, SubscriptionUsage,
};
use tp_subs::ParsedNode;
use tp_xrayconf::OutboundSpec;

/// Full on-disk subscription record.
/// The URL may contain tokens. Keep it within the state file, memory and SubscriptionView. Use
/// redact_url for all logs and errors.
#[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SubscriptionRecord {
    pub id: String,
    /// Original user-supplied URL, including any tokens.
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announcement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<SubscriptionUsage>,
    /// Last successful fetch timestamp, or None if a fetch has never succeeded.
    #[serde(default)]
    pub fetched_at_ms: Option<u64>,
    /// Persist fetched nodes so the catalog is available offline after startup.
    #[serde(default)]
    pub nodes: Vec<ParsedNode>,
    /// Most recent fetch error, cleared on success.
    #[serde(default)]
    pub last_error: Option<ErrorBody>,
}

impl SubscriptionRecord {
    pub fn fetched(id: &SubscriptionId, url: &str, parsed: tp_subs::Subscription) -> Self {
        Self {
            id: id.to_string(),
            url: url.to_owned(),
            fetched_at_ms: Some(tp_contract::model::now_ms()),
            announcement: parsed.announcement,
            profile_title: parsed.profile_title,
            usage: parsed.usage,
            nodes: parsed.nodes,
            last_error: None,
        }
    }
}

#[derive(Default)]
pub struct Catalog {
    subscriptions: Vec<SubscriptionRecord>,
    manual: Vec<ParsedNode>,
    // Source precedence differs from subscription display order. Store only the
    // slot in subscriptions, never another copy of a provider's nodes.
    order: Vec<(NodeSource, usize)>,
    probes: HashMap<NodeId, (u64, ProbeResult)>,
}

// Node IDs alone do not capture credentials and transport settings.
fn outbound_hash(node: &ParsedNode) -> u64 {
    let mut hash = DefaultHasher::new();
    node.outbound.hash(&mut hash);
    hash.finish()
}

impl Catalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscriptions(&self) -> &[SubscriptionRecord] {
        &self.subscriptions
    }

    pub fn manual(&self) -> &[ParsedNode] {
        &self.manual
    }

    fn ordered(&self) -> impl Iterator<Item = (&NodeSource, &[ParsedNode])> {
        self.order.iter().map(|(key, index)| {
            let nodes = match key {
                NodeSource::Manual => &self.manual,
                NodeSource::Subscription { .. } => &self.subscriptions[*index].nodes,
            };
            (key, nodes.as_slice())
        })
    }

    pub fn set_manual(&mut self, nodes: Vec<ParsedNode>) {
        if !self.order.iter().any(|(key, _)| *key == NodeSource::Manual) {
            self.order.push((NodeSource::Manual, 0));
        }
        self.manual = nodes;
        self.prune_probes();
    }

    pub fn add_subscription(&mut self, record: SubscriptionRecord) {
        self.subscriptions.push(record);
        self.index_subscription(self.subscriptions.len() - 1);
    }

    fn index_subscription(&mut self, index: usize) {
        let record = &self.subscriptions[index];
        if record.nodes.is_empty() {
            return;
        }
        let key = NodeSource::Subscription {
            id: SubscriptionId::new(&record.id),
        };
        if let Some((_, slot)) = self.order.iter_mut().find(|(source, _)| *source == key) {
            *slot = index;
        } else if record.id == "local" {
            self.order.insert(0, (key, index));
        } else {
            self.order.push((key, index));
        }
        self.prune_probes();
    }

    fn subscription_index(&self, id: &SubscriptionId) -> Option<usize> {
        self.subscriptions.iter().position(|r| r.id == id.as_str())
    }

    pub fn remove_subscription(
        &mut self,
        id: &SubscriptionId,
        save: impl FnOnce(&[SubscriptionRecord]) -> Result<(), ErrorBody>,
    ) -> Result<(), ErrorBody> {
        let index = self
            .subscription_index(id)
            .ok_or_else(|| not_found("Subscription not found"))?;
        let removed = self.subscriptions.remove(index);
        if let Err(error) = save(&self.subscriptions) {
            self.subscriptions.insert(index, removed);
            return Err(error);
        }
        self.order.retain_mut(|(key, slot)| {
            if *slot > index {
                *slot -= 1;
            }
            !matches!(key, NodeSource::Subscription {id: source} if source == id)
        });
        self.prune_probes();
        Ok(())
    }

    // Recheck the ID after the fetch. The caller holds the catalog lock through the save.
    pub fn refresh(
        &mut self,
        id: &SubscriptionId,
        result: Result<tp_subs::Subscription, ErrorBody>,
        save: impl FnOnce(&[SubscriptionRecord]) -> Result<(), ErrorBody>,
    ) -> Result<(usize, Option<String>), ErrorBody> {
        let index = self
            .subscription_index(id)
            .ok_or_else(|| not_found(format!("Subscription {id} does not exist")))?;
        let current = &mut self.subscriptions[index];
        match result {
            Ok(mut parsed) => {
                let info = (parsed.nodes.len(), parsed.warning.take());
                let record = SubscriptionRecord::fetched(id, &current.url, parsed);
                let previous = std::mem::replace(current, record);
                if let Err(error) = save(&self.subscriptions) {
                    self.subscriptions[index] = previous;
                    return Err(error);
                }
                self.index_subscription(index);
                Ok(info)
            }
            Err(error) => {
                let previous = current.last_error.replace(error.clone());
                if let Err(save_error) = save(&self.subscriptions) {
                    self.subscriptions[index].last_error = previous;
                    return Err(save_error);
                }
                Err(error)
            }
        }
    }

    /// Find every source containing this node, in catalog order.
    /// Connections use the first match. Deletion checks whether another copy remains.
    pub fn entries_for<'catalog, 'id>(
        &'catalog self,
        id: &'id NodeId,
    ) -> impl Iterator<Item = (&'catalog NodeSource, &'catalog ParsedNode)> + use<'catalog, 'id>
    {
        self.ordered().filter_map(move |(source, nodes)| {
            let node = nodes.iter().find(|node| &node.id == id)?;
            Some((source, node))
        })
    }

    /// Filter by source before deduplicating IDs so shared portals remain manageable.
    pub fn list(&self, filter: Option<&NodeSource>) -> Vec<NodeView> {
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

    pub fn unique_nodes(&self) -> impl Iterator<Item = &ParsedNode> {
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

    pub fn probe(&self, id: &NodeId) -> Option<&ProbeResult> {
        self.probes.get(id).map(|(_, result)| result)
    }

    /// Ignore a late measurement if a refresh replaced the configuration mid-probe.
    pub fn record_probe(&mut self, spec: &OutboundSpec, result: &ProbeResult) -> bool {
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
    pub fn get_parsed(&self, id: &NodeId) -> Option<&ParsedNode> {
        self.entries_for(id).next().map(|(_, node)| node)
    }

    /// Convert to the minimal shape used by tp-xrayconf. Return NotFound for a missing ID.
    pub fn outbound_spec(&self, id: &NodeId) -> Result<OutboundSpec, ErrorBody> {
        let node = self.get_parsed(id).ok_or_else(|| {
            not_found(format!(
                "Cannot generate configuration: node {id} is absent from the current catalog"
            ))
            .with_detail(serde_json::json!({ "node_id": id.as_str() }))
        })?;
        Ok(OutboundSpec {
            node_id: node.id.clone(),
            outbound: node.outbound.clone(),
            sniffing: node.sniffing.clone(),
        })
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

    #[test]
    fn refresh_discards_obsolete_probes_even_with_the_same_id() {
        let mut catalog = Catalog::new();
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
        let mut catalog = Catalog::new();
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
            .refresh(&SubscriptionId::new("first"), changed, |_| Ok(()))
            .unwrap();
        assert!(catalog.probe(&node.id).is_none());
        assert!(!catalog.record_probe(&spec, &result));
        let current = catalog.outbound_spec(&node.id).unwrap();
        assert!(catalog.record_probe(&current, &result));
        catalog
            .remove_subscription(&SubscriptionId::new("second"), |_| Ok(()))
            .unwrap();
        assert_eq!(catalog.probe(&node.id), Some(&result));
    }

    #[test]
    fn failed_save_or_late_refresh_cannot_replace_the_active_source() {
        let mut catalog = Catalog::new();
        let node = parsed("vless", "example.test", "shared");
        let id = SubscriptionId::new("first");
        catalog.add_subscription(subscription("first", vec![node.clone()]));
        catalog.add_subscription(subscription("second", vec![node.clone()]));
        let spec = catalog.outbound_spec(&node.id).unwrap();
        let result = ProbeResult::measured(node.id.clone(), 10, 1);
        assert!(catalog.record_probe(&spec, &result));
        let replacement = || tp_subs::parse("trojan://fake@new.example:443#NEW");
        for fetch in [replacement(), tp_subs::parse("")] {
            let failure = ErrorBody::new(ErrorCode::Io, "write failed");
            let error = catalog
                .refresh(&id, fetch, |_| Err(failure.clone()))
                .unwrap_err();
            assert_eq!(error, failure);
            assert!(catalog.subscriptions()[0].last_error.is_none());
            assert_eq!(catalog.get_parsed(&node.id), Some(&node));
            assert_eq!(catalog.probe(&node.id), Some(&result));
        }
        let error = catalog
            .remove_subscription(&id, |remaining| {
                assert_eq!(remaining.len(), 1);
                assert_eq!(remaining[0].id, "second");
                Err(ErrorBody::new(ErrorCode::Io, "write failed"))
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        assert_eq!(catalog.subscriptions()[0].id, "first");
        assert_eq!(catalog.subscriptions()[1].id, "second");
        assert_eq!(catalog.list(None)[0].source, Some(sub_source("first")));
        assert_eq!(catalog.probe(&node.id), Some(&result));

        catalog.remove_subscription(&id, |_| Ok(())).unwrap();
        let error = catalog
            .refresh(&id, replacement(), |_| panic!("deleted subscription"))
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(catalog.list(None)[0].source, Some(sub_source("second")));
    }

    fn sub_source(id: &str) -> NodeSource {
        NodeSource::Subscription {
            id: SubscriptionId::new(id),
        }
    }

    #[test]
    fn replace_and_list_keeps_source_attribution() {
        let mut catalog = Catalog::new();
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
        let mut catalog = Catalog::new();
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
        let mut catalog = Catalog::new();
        let old = parsed("vless", "old.example.com", "OLD");
        catalog.add_subscription(subscription("s1", vec![old.clone()]));
        assert!(catalog.outbound_spec(&old.id).is_ok());

        let changed = tp_subs::parse("trojan://fake@new.example:443#NEW");
        catalog
            .refresh(&SubscriptionId::new("s1"), changed, |_| Ok(()))
            .unwrap();
        let error = catalog.outbound_spec(&old.id).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn outbound_spec_carries_node_id_and_content_without_tag() {
        let mut catalog = Catalog::new();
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
