use tp_contract::error::{conflict, internal, not_found, unsupported, ErrorBody};
use tp_contract::model::{Capability, SubscriptionId, SubscriptionView};
use tp_ipc::Client;

use crate::{output, portals, SubscriptionTarget};

pub(super) fn select<'a>(
    items: &'a [SubscriptionView],
    target: &SubscriptionTarget,
) -> Result<&'a SubscriptionView, ErrorBody> {
    let explicit = target.id.is_some();
    let value = target
        .id
        .as_ref()
        .or(target.subscription.as_ref())
        .ok_or_else(|| crate::bad_request("Specify a subscription name or ID"))?;
    let matches: Vec<_> = items
        .iter()
        .filter(|item| {
            item.id.as_str() == value || (!explicit && output::subscription_name(item) == *value)
        })
        .collect();
    let item = match matches.as_slice() {
        [] => {
            return Err(not_found(format!(
                "No subscription matches {value:?}. See `tp subscription list -v`."
            )))
        }
        [item] => *item,
        _ if explicit => return Err(duplicate_id()),
        _ => {
            let ids = matches
                .iter()
                .map(|s| output::clean(s.id.as_str()))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(conflict(format!(
                "Multiple subscriptions match {value:?}. Choose one with --id ({ids})."
            )));
        }
    };
    // A legacy catalog can contain duplicate IDs even when the displayed names differ.
    if items.iter().filter(|s| s.id == item.id).count() > 1 {
        return Err(duplicate_id());
    }
    Ok(item)
}

fn duplicate_id() -> ErrorBody {
    conflict("Multiple subscriptions share this ID. Cannot select one safely.")
}

pub(super) async fn resolve(
    client: &Client,
    target: SubscriptionTarget,
) -> Result<SubscriptionId, ErrorBody> {
    if !client
        .hello()
        .capabilities
        .contains(&Capability::Subscriptions)
    {
        return target.id.map(SubscriptionId::new).ok_or_else(|| {
            unsupported("Subscription names require catalog access. Specify --id instead.")
        });
    }
    let items = portals::subscriptions(client).await?;
    Ok(select(&items, &target)?.id.clone())
}

pub(super) fn json(
    sub: &SubscriptionView,
    include_urls: bool,
) -> Result<serde_json::Value, ErrorBody> {
    let mut value = serde_json::to_value(sub).map_err(|e| internal(e.to_string()))?;
    if !include_urls {
        value
            .as_object_mut()
            .ok_or_else(|| internal("Expected subscription fields"))?
            .remove("url");
    }
    value["name"] = output::subscription_name(sub).into();
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tp_contract::error::ErrorCode;

    fn sub(id: &str, title: &str) -> SubscriptionView {
        serde_json::from_value(serde_json::json!({
            "id": id, "url": "https://example.invalid/private", "node_count": 1,
            "profile_title": title, "usage": {"used_bytes": 100, "total_bytes": 0, "expires_at_ms": 1800000000000_u64}
        })).unwrap()
    }

    #[test]
    fn exact_names_and_ids_must_select_one_record() {
        let name = |s: &str| SubscriptionTarget {
            subscription: Some(s.into()),
            id: None,
        };
        let id = |s: &str| SubscriptionTarget {
            id: Some(s.into()),
            subscription: None,
        };
        let items = [
            sub("a", "Personal"),
            sub("b", "Personal"),
            sub("c", "a"),
            sub("d", ""),
        ];
        assert_eq!(
            select(&items, &name("example.invalid"))
                .unwrap()
                .id
                .as_str(),
            "d"
        );
        assert_eq!(
            select(&items, &name("personal")).unwrap_err().code,
            ErrorCode::NotFound
        );
        for value in ["a", "Personal"] {
            let error = select(&items, &name(value)).unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            assert!(error.message.contains("--id"));
        }
        assert_eq!(select(&items, &id("a")).unwrap().id.as_str(), "a");
        assert_eq!(
            select(&items, &id("Personal")).unwrap_err().code,
            ErrorCode::NotFound
        );
        let legacy = [sub("a", "One"), sub("a", "Two")];
        for target in [name("One"), id("a")] {
            assert_eq!(
                select(&legacy, &target).unwrap_err().code,
                ErrorCode::Conflict
            );
        }
    }

    #[test]
    fn details_include_usage_and_expiry_without_credentials() {
        let item = sub("unique-id", "Personal");
        let text = output::subscription_details(&item, 0);
        for expected in [
            "Personal",
            "1 portal",
            "Unlimited",
            "2027-01-15 08:00 UTC",
            "unique-id",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!text.contains("private"));
        let items = &[item];
        for verbose in [true, false] {
            assert_eq!(
                output::subscription_list(items, verbose, 0, 100).contains("unique-id"),
                verbose
            );
        }
    }
}
