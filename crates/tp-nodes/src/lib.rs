//! Catalog of imported nodes and cached probes. The daemon stores the selected ID in settings.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use tp_contract::error::{not_found, ErrorBody};
use tp_contract::model::{NodeId, NodeSource, NodeView, ProbeResult};
use tp_subs::ParsedNode;
use tp_xrayconf::OutboundSpec;

/// Nodes from one source, either a subscription or a manual import.
#[derive(Clone, Debug)]
struct SourceNodes {
    source: NodeSource,
    nodes: Vec<ParsedNode>,
}

/// Catalog grouped by source, in lookup order.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    sources: Vec<SourceNodes>,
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

    /// Replace every node belonging to a source, for both subscription refreshes and manual imports.
    ///
    /// Replacing the whole group ensures nodes removed upstream disappear from the catalog.
    pub fn replace_source(&mut self, source: NodeSource, nodes: Vec<ParsedNode>) {
        match self.sources.iter_mut().find(|entry| entry.source == source) {
            Some(entry) => entry.nodes = nodes,
            None => self.sources.push(SourceNodes { source, nodes }),
        }
        self.prune_probes();
    }

    /// Remove a source when its subscription is deleted.
    pub fn remove_source(&mut self, source: &NodeSource) {
        self.sources.retain(|entry| entry.source != *source);
        self.prune_probes();
    }

    /// Borrow this source's full connection configs, which may contain credentials.
    /// Use [`Self::list_from`] for IPC responses.
    pub fn parsed_nodes_from(&self, source: &NodeSource) -> &[ParsedNode] {
        self.sources
            .iter()
            .find(|entry| &entry.source == source)
            .map_or(&[], |entry| entry.nodes.as_slice())
    }

    /// Find every source containing this node, in catalog order.
    /// Connections use the first match. Deletion checks whether another copy remains.
    pub fn entries_for<'catalog, 'id>(
        &'catalog self,
        id: &'id NodeId,
    ) -> impl Iterator<Item = (&'catalog NodeSource, &'catalog ParsedNode)> + use<'catalog, 'id>
    {
        self.sources.iter().filter_map(move |entry| {
            let node = entry.nodes.iter().find(|node| &node.id == id)?;
            Some((&entry.source, node))
        })
    }

    /// Return one display summary per node ID, using the first source in catalog order.
    pub fn list(&self) -> Vec<NodeView> {
        self.collect_views(None)
    }

    /// Return one display summary per node ID in this source, including IDs shared with other sources.
    pub fn list_from(&self, source: &NodeSource) -> Vec<NodeView> {
        self.collect_views(Some(source))
    }

    fn collect_views(&self, filter: Option<&NodeSource>) -> Vec<NodeView> {
        // Replace the redundant source with the smaller sharing hint so a list that
        // fit in one IPC frame before sharing still fits.
        let manual_only = filter == Some(&NodeSource::Manual);
        let mut seen = std::collections::HashSet::new();
        let mut views = Vec::new();
        for entry in &self.sources {
            if filter.is_some_and(|source| source != &entry.source) {
                continue;
            }
            for node in &entry.nodes {
                if !seen.insert(&node.id) {
                    continue;
                }
                views.push(NodeView {
                    id: node.id.clone(),
                    name: node.name.clone(),
                    protocol: node.protocol.clone(),
                    endpoint: node.endpoint.clone(),
                    source: (!manual_only).then(|| entry.source.clone()),
                    shareable: manual_only && node.original_link.is_some(),
                    probe: None,
                });
            }
        }
        views
    }

    pub fn unique_nodes(&self) -> impl Iterator<Item = &ParsedNode> {
        let mut seen = std::collections::HashSet::new();
        self.sources
            .iter()
            .flat_map(|s| &s.nodes)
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
    use tp_contract::model::SubscriptionId;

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
        catalog.replace_source(NodeSource::Manual, vec![node.clone()]);
        let spec = catalog.outbound_spec(&node.id).unwrap();
        let result = ProbeResult::measured(node.id.clone(), 42, 1);
        assert!(catalog.record_probe(&spec, &result));
        catalog.replace_source(NodeSource::Manual, vec![node.clone()]);
        assert_eq!(catalog.probe(&spec.node_id), Some(&result));
        node.outbound["settings"] = json!({});
        catalog.replace_source(NodeSource::Manual, vec![node]);
        assert!(!catalog.record_probe(&spec, &result));
        assert!(catalog.probe(&spec.node_id).is_none());
    }

    #[test]
    fn probe_follows_the_first_source_for_a_shared_id() {
        let mut catalog = Catalog::new();
        let mut node = parsed("vless", "example.test", "shared");
        catalog.replace_source(sub_source("first"), vec![]);
        catalog.replace_source(sub_source("second"), vec![node.clone()]);
        let spec = catalog.outbound_spec(&node.id).unwrap();
        let result = ProbeResult::measured(node.id.clone(), 42, 1);
        assert!(catalog.record_probe(&spec, &result));
        node.outbound["settings"] = json!({});
        catalog.replace_source(sub_source("first"), vec![node.clone()]);
        assert!(catalog.probe(&node.id).is_none());
        assert!(!catalog.record_probe(&spec, &result));
        let current = catalog.outbound_spec(&node.id).unwrap();
        assert!(catalog.record_probe(&current, &result));
        catalog.remove_source(&sub_source("second"));
        assert_eq!(catalog.probe(&node.id), Some(&result));
    }

    fn sub_source(id: &str) -> NodeSource {
        NodeSource::Subscription {
            id: SubscriptionId::new(id),
        }
    }

    #[test]
    fn replace_and_list_keeps_source_attribution() {
        let mut catalog = Catalog::new();
        catalog.replace_source(
            sub_source("s1"),
            vec![parsed("vless", "a.example.com", "A")],
        );
        catalog.replace_source(
            NodeSource::Manual,
            vec![parsed("trojan", "b.example.com", "B")],
        );

        let views = catalog.list();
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
        catalog.replace_source(sub_source("s1"), vec![node.clone()]);
        catalog.replace_source(NodeSource::Manual, vec![node]);
        let all = catalog.list();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].source, Some(sub_source("s1")));
        assert_eq!(catalog.list_from(&sub_source("s1")), all);
        assert!(catalog.list_from(&sub_source("missing")).is_empty());
        let manual = catalog.list_from(&NodeSource::Manual);
        assert_eq!(manual.len(), 1);
        assert_eq!(manual[0].id, all[0].id);
        assert_eq!(manual[0].source, None);
    }

    #[test]
    fn outbound_spec_rejects_a_node_removed_by_refresh() {
        let mut catalog = Catalog::new();
        let old = parsed("vless", "old.example.com", "OLD");
        catalog.replace_source(sub_source("s1"), vec![old.clone()]);
        assert!(catalog.outbound_spec(&old.id).is_ok());

        catalog.replace_source(
            sub_source("s1"),
            vec![parsed("vless", "new.example.com", "NEW")],
        );
        let error = catalog.outbound_spec(&old.id).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn outbound_spec_carries_node_id_and_content_without_tag() {
        let mut catalog = Catalog::new();
        let node = parsed("vless", "a.example.com", "A");
        catalog.replace_source(sub_source("s1"), vec![node.clone()]);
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
