//! A subscription may publish several ordered rule sets. A picker number is
//! scoped to one fetch; it is never used to restore approval after a refresh.
use super::{Catalog, SubscriptionRecord};
use std::borrow::Cow;
use std::collections::HashSet;
use tp_contract::model::{RoutingSource, SubscriptionId, TcpAction, TcpRule};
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
            if counts[&node.id] == 1 && !node.tcp_rules.is_empty() && seen.insert(policy(node)) {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tp_contract::model::TcpMatch;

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
        assert!(catalog.active_policy().is_none());
    }
}
