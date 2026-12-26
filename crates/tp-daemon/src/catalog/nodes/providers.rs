//! A subscription may publish several ordered rule sets. A picker number is
//! scoped to one fetch; it is never used to restore approval after a refresh.
use super::{write_json, Catalog, SubscriptionRecord};
use crate::routing;
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;
use tp_contract::error::{bad_request, conflict, ErrorBody, ErrorCode};
use tp_contract::model::{
    ProviderRule, ProviderSource, RoutingSource, RuleKind, SubscriptionId, TcpAction, TcpMatch,
    TcpRule,
};
use tp_subs::ParsedNode;

// With profile DNS, Xray always resolves Direct destinations to IPs.
// Preserve that choice if the user takes the policy to a plain proxy.
// Use the very same rules for grouping, refresh and session compilation.
fn policy(node: &ParsedNode) -> Cow<'_, [TcpRule]> {
    let mut rules = Cow::Borrowed(node.tcp_rules.as_slice());
    if node.dns.is_some() && rules.iter().any(|r| r.action == TcpAction::Direct) {
        for rule in rules.to_mut() {
            if rule.action == TcpAction::Direct {
                rule.action = TcpAction::DirectIp;
            }
        }
    }
    rules
}

impl SubscriptionRecord {
    pub(super) fn index_policies(&mut self) {
        self.policy_nodes.clear();
        if self.id == "local" || self.fetched_at_ms.is_none() {
            self.approved_policy = None;
            return;
        }
        let mut counts = std::collections::HashMap::new();
        for node in &self.nodes {
            *counts.entry(&node.id).or_insert(0usize) += 1;
        }
        let mut seen = HashSet::new();
        for (index, node) in self.nodes.iter().enumerate() {
            if counts[&node.id] == 1
                && !node.tcp_rules.is_empty()
                && seen.insert((policy(node), &node.sniffing))
            {
                self.policy_nodes.push(index);
            }
        }
        // Never activate a hidden or ambiguous saved selection.
        if self.approved_index().is_none() {
            self.approved_policy = None;
        }
    }

    fn approved_index(&self) -> Option<usize> {
        let id = self.approved_policy.as_ref()?;
        self.policy_nodes
            .iter()
            .position(|&index| self.nodes[index].id == *id)
    }

    fn source(&self, index: usize) -> RoutingSource {
        RoutingSource {
            id: SubscriptionId::new(&self.id),
            fetched_at_ms: self
                .fetched_at_ms
                .expect("only fetched records have policies"),
            policy: (index + 1) as u32,
        }
    }

    pub(super) fn retain_approval(&mut self, previous: &Self) {
        let Some(index) = previous.approved_index() else {
            return;
        };
        let old = &previous.nodes[previous.policy_nodes[index]];
        // Follow the actual policy, not the portal name or menu position.
        let rules = policy(old);
        let retained = self
            .policy_nodes
            .iter()
            .map(|&i| &self.nodes[i])
            .find(|node| policy(node) == rules && node.sniffing == old.sniffing)
            .map(|node| node.id.clone());
        self.approved_policy = retained;
    }
}

impl Catalog {
    fn approved_record(&self) -> Option<&SubscriptionRecord> {
        let mut selected = self
            .subscriptions
            .iter()
            .filter(|r| r.approved_policy.is_some());
        let record = selected.next()?;
        if selected.next().is_some() {
            return None;
        }
        self.unique_index(&SubscriptionId::new(&record.id)).ok()?;
        Some(record)
    }

    pub(crate) fn active_policy(&self) -> Option<(RoutingSource, Cow<'_, [TcpRule]>)> {
        let record = self.approved_record()?;
        let index = record.approved_index()?;
        Some((
            record.source(index),
            policy(&record.nodes[record.policy_nodes[index]]),
        ))
    }

    pub(crate) fn routing_sources(&self) -> Vec<ProviderSource> {
        let active = self.approved_record();
        let mut sources = Vec::new();
        for record in &self.subscriptions {
            if record.policy_nodes.is_empty()
                || self.unique_index(&SubscriptionId::new(&record.id)).is_err()
            {
                continue;
            }
            for (i, &index) in record.policy_nodes.iter().enumerate() {
                let node = &record.nodes[index];
                sources.push(ProviderSource {
                    source: record.source(i),
                    portal: (record.policy_nodes.len() > 1).then(|| node.name.clone()),
                    selected: active.is_some_and(|r| {
                        r.id == record.id && r.approved_policy.as_ref() == Some(&node.id)
                    }),
                });
            }
        }
        sources
    }

    fn resolve_policy(&self, source: &RoutingSource) -> Result<(usize, &ParsedNode), ErrorBody> {
        let index = self.unique_index(&source.id)?;
        let record = &self.subscriptions[index];
        if record.fetched_at_ms == Some(source.fetched_at_ms) && source.policy > 0 {
            if let Some(&i) = record.policy_nodes.get(source.policy as usize - 1) {
                return Ok((index, &record.nodes[i]));
            }
        }
        Err(conflict(
            "Review the current rules before selecting this source",
        ))
    }

    pub(crate) fn set_routing_source(
        &mut self,
        source: Option<&RoutingSource>,
        path: &Path,
        geo: &tp_xray::GeoData,
    ) -> Result<(), ErrorBody> {
        // An empty in-memory catalog does not prove there is no saved Direct exception.
        if self.subscriptions_unreadable {
            return Err(ErrorBody::new(
                ErrorCode::Io,
                "Could not verify saved rules. Restore the subscriptions file and restart the daemon.",
            ));
        }
        let next = if let Some(key) = source {
            let (index, node) = self.resolve_policy(key)?;
            routing::validate_groups(&node.tcp_rules, geo)?;
            Some((index, node.id.clone()))
        } else {
            None
        };
        if next.is_none()
            && self
                .subscriptions
                .iter()
                .all(|r| r.approved_policy.is_none())
        {
            return Ok(());
        }
        let previous: Vec<_> = self
            .subscriptions
            .iter_mut()
            .map(|r| r.approved_policy.take())
            .collect();
        if let Some((index, id)) = next {
            self.subscriptions[index].approved_policy = Some(id);
        }
        if let Err(error) = write_json(path, &self.subscriptions) {
            for (record, old) in self.subscriptions.iter_mut().zip(previous) {
                record.approved_policy = old;
            }
            return Err(error);
        }
        Ok(())
    }

    pub(crate) fn provider_page(
        &self,
        source: &RoutingSource,
        offset: u32,
    ) -> Result<(Vec<ProviderRule>, u32), ErrorBody> {
        let (_, node) = self.resolve_policy(source)?;
        // Imported names are bounded to 253 bytes. Keep even worst-case
        // pages comfortably under the IPC frame limit without splitting rows.
        const PAGE_SIZE: usize = 1024;
        let mut rows = Vec::new();
        let mut total = 0;
        for rule in &node.tcp_rules {
            let names: &[String] = match &rule.matcher {
                TcpMatch::Domains(names) | TcpMatch::Ips(names) => names,
                TcpMatch::BitTorrent => &[],
            };
            let count = names.len().max(1);
            let skip = (offset as usize).saturating_sub(total);
            total += count;
            if skip >= count || rows.len() == PAGE_SIZE {
                continue;
            }
            let route = routing::route(rule.action);
            if names.is_empty() {
                rows.push(ProviderRule {
                    target: "bittorrent".into(),
                    kind: RuleKind::Protocol,
                    route,
                });
            } else {
                for raw in names.iter().skip(skip).take(PAGE_SIZE - rows.len()) {
                    let (kind, target) = match &rule.matcher {
                        TcpMatch::Ips(_) => match raw.strip_prefix("geoip:") {
                            Some(group) => (RuleKind::Geoip, group),
                            None if raw.contains('/') => (RuleKind::Cidr, raw.as_str()),
                            None => (RuleKind::Ip, raw.as_str()),
                        },
                        _ => routing::target(raw),
                    };
                    rows.push(ProviderRule {
                        target: target.to_owned(),
                        kind,
                        route,
                    });
                }
            }
        }
        if offset as usize > total {
            return Err(bad_request("Invalid provider rule offset"));
        }
        Ok((rows, total as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(id: &str) -> SubscriptionRecord {
        let mut nodes =
            tp_subs::parse_links("trojan://test@a.test:443#One\ntrojan://test@b.test:443#Two")
                .unwrap();
        for node in &mut nodes {
            node.tcp_rules = vec![
                TcpRule {
                    matcher: TcpMatch::Domains(vec!["full:a.test".into()]),
                    action: TcpAction::Direct,
                },
                TcpRule {
                    matcher: TcpMatch::BitTorrent,
                    action: TcpAction::Block,
                },
            ];
        }
        SubscriptionRecord {
            id: id.into(),
            fetched_at_ms: Some(10),
            nodes,
            ..Default::default()
        }
    }

    #[test]
    fn grouping_matches_session_rules_even_when_the_portal_has_different_dns() {
        let mut original = record("a");
        original.nodes[1].tcp_rules[0].action = TcpAction::DirectIp;
        original.index_policies();
        assert_eq!(original.policy_nodes.len(), 2);
        for node in &mut original.nodes {
            node.dns = Some(
                serde_json::from_value(json!({"servers":["https://dns.test/query"]})).unwrap(),
            );
        }
        original.index_policies();
        assert_eq!(original.policy_nodes.len(), 1);
        original.approved_policy = Some(original.nodes[0].id.clone());
        let mut updated = record("a");
        updated.nodes[0].tcp_rules[0].action = TcpAction::DirectIp;
        updated.index_policies();
        updated.retain_approval(&original);
        assert_eq!(updated.approved_policy, original.approved_policy);
        let mut catalog = Catalog::default();
        catalog.add_subscription(original);
        assert_eq!(
            catalog.active_policy().unwrap().1[0].action,
            TcpAction::DirectIp
        );
        updated.nodes[0].tcp_rules.reverse();
        updated.index_policies();
        updated.retain_approval(&catalog.subscriptions[0]);
        assert!(updated.approved_policy.is_none());
    }

    #[test]
    fn hidden_saved_approval_cannot_enable_a_bypass() {
        let mut record = record("a");
        record.approved_policy = Some(record.nodes[1].id.clone());
        let mut catalog = Catalog::default();
        catalog.add_subscription(record);
        assert_eq!(catalog.routing_sources().len(), 1);
        assert!(!catalog.routing_sources()[0].selected);
        assert!(catalog.active_policy().is_none());
    }

    #[test]
    fn unavailable_groups_cannot_replace_the_selected_policy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("subscriptions.json");
        let geo = tp_xray::GeoData::default();
        let mut catalog = Catalog::default();
        catalog.add_subscription(record("existing"));
        let mut other = record("other");
        other.nodes[0].tcp_rules[0].matcher = TcpMatch::Domains(vec!["geosite:missing".into()]);
        other.nodes[1].tcp_rules[0].matcher = TcpMatch::Ips(vec!["geoip:missing".into()]);
        catalog.add_subscription(other);
        let sources = catalog.routing_sources();
        assert_eq!(sources.len(), 3);
        catalog
            .set_routing_source(Some(&sources[0].source), &path, &geo)
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        let (page, _) = catalog.provider_page(&sources[2].source, 0).unwrap();
        assert_eq!(page[0].kind, RuleKind::Geoip);
        assert_eq!(page[0].target, "missing");
        for candidate in &sources[1..] {
            assert_eq!(
                catalog
                    .set_routing_source(Some(&candidate.source), &path, &geo)
                    .unwrap_err()
                    .code,
                tp_contract::error::ErrorCode::InvalidRequest
            );
            assert_eq!(catalog.active_policy().unwrap().0, sources[0].source);
            assert_eq!(std::fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn approval_is_exclusive_atomic_and_never_inherited_from_old_opt_ins() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("subscriptions.json");
        let geo = tp_xray::GeoData::default();
        let mut data = serde_json::to_value(record("a")).unwrap();
        data["tcp_routing_enabled"] = json!(true);
        let mut catalog = Catalog::default();
        catalog.add_subscription(serde_json::from_value(data).unwrap());
        catalog.add_subscription(record("b"));
        let sources = catalog.routing_sources();
        assert_eq!(sources.len(), 2);
        assert!(catalog.active_policy().is_none());
        let mut invalid = sources[0].source.clone();
        invalid.policy = 0;
        assert!(catalog
            .set_routing_source(Some(&invalid), &path, &geo)
            .is_err());
        catalog
            .set_routing_source(Some(&sources[0].source), &path, &geo)
            .unwrap();
        assert!(catalog
            .set_routing_source(Some(&sources[1].source), &path.join("bad"), &geo)
            .is_err());
        assert!(catalog.routing_sources()[0].selected);
        catalog
            .set_routing_source(Some(&sources[1].source), &path, &geo)
            .unwrap();
        let choices = catalog.routing_sources();
        assert!(!choices[0].selected && choices[1].selected);
        let node = catalog.subscriptions[1].nodes[0].clone();
        catalog.set_manual(vec![node.clone()]);
        assert!(catalog.connection_entry(&node.id).is_ok());
        assert!(catalog
            .outbound_spec(&node.id)
            .unwrap()
            .tcp_rules
            .is_empty());
        catalog.add_subscription(record("b"));
        assert!(catalog.active_policy().is_none());
        assert!(catalog
            .set_routing_source(Some(&sources[1].source), &path, &geo)
            .is_err());
    }
}
