use std::time::SystemTime;

use tp_contract::error::{bad_request, conflict, internal, not_found, unsupported, ErrorBody};
use tp_contract::model::{timestamp_ms, Capability, SubscriptionId, SubscriptionView};
use tp_contract::protocol::{Request, Response};
use tp_ipc::Client;

use crate::{
    ipc::{request_ok, unexpected},
    output, print_json, read_payload, Options, SubscriptionCommand, SubscriptionTarget,
    LABEL_TIMEOUT,
};

pub(super) async fn run(opts: &Options, command: SubscriptionCommand) -> Result<(), ErrorBody> {
    let client;
    match command {
        SubscriptionCommand::Show(target) => {
            client = opts.open(Some(Capability::Subscriptions), &[]).await?;
            let subscriptions = list(&client, false).await?;
            let sub = select(&subscriptions, &target)?;
            if opts.json {
                print_json(&json(sub, false)?)?;
            } else {
                print!(
                    "{}",
                    output::subscription_details(sub, timestamp_ms(SystemTime::now()))
                );
            }
        }
        SubscriptionCommand::List { include_urls } => {
            if include_urls && !opts.json {
                return Err(bad_request(
                    "--include-urls requires --json. Full URLs may contain credentials.",
                ));
            }
            client = opts.open(Some(Capability::Subscriptions), &[]).await?;
            let subscriptions = list(&client, !opts.json).await?;
            if opts.json {
                let items = subscriptions
                    .iter()
                    .map(|sub| json(sub, include_urls))
                    .collect::<Result<Vec<_>, _>>()?;
                print_json(&items)?;
            } else {
                print!(
                    "{}",
                    output::subscription_list(
                        &subscriptions,
                        opts.verbose,
                        timestamp_ms(SystemTime::now()),
                        output::columns()
                    )
                );
            }
        }
        SubscriptionCommand::Add { mut url } => {
            read_payload(&mut url)?;
            client = opts.open(Some(Capability::SubscriptionFetch), &[]).await?;
            let reply = client.request(Request::AddSubscription { url }).await?;
            let Response::SubscriptionAdded { id, warning } = &reply else {
                return Err(unexpected("subscription add"));
            };
            if opts.json {
                print_json(&reply)?;
            } else {
                output::warn(warning.as_deref());
                confirmation(&client, "Added", id, opts.verbose).await;
            }
        }
        SubscriptionCommand::Routing { target, tcp } => {
            client = opts
                .open(Some(Capability::SubscriptionTcpRouting), &[])
                .await?;
            let enabled = tcp == "on";
            let (id, fetched_at_ms) = if enabled {
                if !client.supports(Capability::Subscriptions) {
                    return Err(unsupported("TCP routing requires catalog access."));
                }
                let items = list(&client, false).await?;
                let sub = select(&items, &target)?;
                let routing = sub.tcp_routing.as_ref().ok_or_else(|| {
                    unsupported("No supported TCP routing rules. Refresh the subscription first.")
                })?;
                if routing.direct.is_none() {
                    return Err(unsupported(
                        "The list of direct matches exceeds the preview limit.",
                    ));
                }
                (
                    sub.id.clone(),
                    sub.fetched_at_ms
                        .ok_or_else(|| bad_request("Refresh the subscription first"))?,
                )
            } else {
                (resolve(&client, target).await?, 0)
            };
            request_ok(
                &client,
                Request::SetSubscriptionTcpRouting {
                    id,
                    enabled,
                    fetched_at_ms,
                },
            )
            .await?;
            opts.confirm(format_args!(
                "Provider TCP routing {tcp} on next connection. UDP is unchanged."
            ))?;
        }
        SubscriptionCommand::Refresh(target) => {
            client = opts.open(Some(Capability::SubscriptionFetch), &[]).await?;
            let explicit = target.id.is_some();
            let id = resolve(&client, target).await?;
            let reply = client
                .request(Request::RefreshSubscription { id: id.clone() })
                .await?;
            let Response::Ok { warning } = &reply else {
                return Err(unexpected("subscription refresh"));
            };
            if opts.json {
                print_json(&reply)?;
            } else {
                output::warn(warning.as_deref());
                if explicit {
                    println!("Refreshed subscription {}", output::clean(id.as_str()));
                } else {
                    confirmation(&client, "Refreshed", &id, opts.verbose).await;
                }
            }
        }
        SubscriptionCommand::Delete(target) => {
            client = opts.open(Some(Capability::PortalDeletion), &[]).await?;
            let label = target.subscription.clone();
            let id = resolve(&client, target).await?;
            request_ok(&client, Request::DeleteSubscription { id: id.clone() }).await?;
            opts.confirm(format_args!(
                "Deleted subscription {} and its cached portals",
                output::clean(label.as_deref().unwrap_or(id.as_str()))
            ))?;
        }
    }
    client.close().await;
    Ok(())
}

pub(super) async fn list(
    client: &Client,
    summary: bool,
) -> Result<Vec<SubscriptionView>, ErrorBody> {
    match client
        .request(Request::ListSubscriptions { summary })
        .await?
    {
        Response::Subscriptions { subscriptions } => Ok(subscriptions),
        _ => Err(unexpected("subscription list")),
    }
}

async fn confirmation(client: &Client, action: &str, id: &SubscriptionId, verbose: bool) {
    let lookup = async {
        if !client.supports(Capability::Subscriptions) {
            return None;
        }
        // A legacy catalog can have multiple rows for one ID. Only the daemon knows which changed.
        let mut matches = list(client, true)
            .await
            .ok()?
            .into_iter()
            .filter(|sub| sub.id == *id);
        let sub = matches.next()?;
        matches.next().is_none().then_some(sub)
    };
    if let Ok(Some(sub)) = tokio::time::timeout(LABEL_TIMEOUT, lookup).await {
        let unit = if sub.node_count == 1 {
            "portal"
        } else {
            "portals"
        };
        println!(
            "{action} {} · {} {unit}",
            output::subscription_name(&sub),
            sub.node_count
        );
        if verbose {
            println!("  ID  {}", output::clean(id.as_str()));
        }
    } else {
        println!("{action} subscription {}", output::clean(id.as_str()));
    }
}

fn select<'a>(
    items: &'a [SubscriptionView],
    target: &SubscriptionTarget,
) -> Result<&'a SubscriptionView, ErrorBody> {
    let explicit = target.id.is_some();
    let value = target
        .id
        .as_ref()
        .or(target.subscription.as_ref())
        .ok_or_else(|| bad_request("Specify a subscription name or ID"))?;
    let matches: Vec<_> = items
        .iter()
        .filter(|item| {
            item.id.as_str() == value || (!explicit && output::subscription_name(item) == *value)
        })
        .collect();
    let label = output::diagnostic_label(value);
    let item = match matches.as_slice() {
        [] => {
            return Err(not_found(format!(
                "No subscription matches {label:?}. See `tp subscription list -v`."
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
                "Multiple subscriptions match {label:?}. Choose one with --id ({ids})."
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

async fn resolve(client: &Client, target: SubscriptionTarget) -> Result<SubscriptionId, ErrorBody> {
    if let Some(id) = target.id {
        return Ok(SubscriptionId::new(id));
    }
    if !client.supports(Capability::Subscriptions) {
        return Err(unsupported(
            "Subscription names require catalog access. Specify --id instead.",
        ));
    }
    let items = list(client, true).await?;
    Ok(select(&items, &target)?.id.clone())
}

pub(super) fn json(
    sub: &SubscriptionView,
    include_urls: bool,
) -> Result<serde_json::Value, ErrorBody> {
    let mut value = serde_json::to_value(sub).map_err(|e| internal(e.to_string()))?;
    if !include_urls {
        let fields = value
            .as_object_mut()
            .ok_or_else(|| internal("Expected subscription fields"))?;
        for key in ["url", "support_url", "profile_web_page_url"] {
            fields.remove(key);
        }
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
        let url = name("https://example.invalid/test-secret");
        assert!(!select(&items, &url)
            .unwrap_err()
            .message
            .contains("test-secret"));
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
