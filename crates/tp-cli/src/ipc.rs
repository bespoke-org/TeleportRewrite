use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

use tokio::sync::broadcast;
#[cfg(target_os = "macos")]
use tp_contract::error::ErrorCode;
use tp_contract::error::{internal, unsupported, ErrorBody};
use tp_contract::model::{Capability, ConnectionView, Topic};
use tp_contract::protocol::{Event, Request, Response};
use tp_ipc::Client;

use crate::CLIENT_VERSION;

pub(super) async fn status(client: &Client) -> Result<ConnectionView, ErrorBody> {
    match client.request(Request::Status).await? {
        Response::Status(view) => Ok(view),
        _ => Err(unexpected("status")),
    }
}

// Subscribe before submission so an immediate completion event cannot be missed.
pub(super) async fn submit(
    client: &Client,
    request: Request,
    action: &str,
) -> Result<broadcast::Receiver<Event>, ErrorBody> {
    let events = client.events();
    match client.request(request).await? {
        Response::Accepted => Ok(events),
        _ => Err(unexpected(action)),
    }
}

#[cfg(target_os = "macos")]
pub(super) async fn connect_managed(
    socket: std::io::Result<PathBuf>,
    topics: &[Topic],
) -> Result<Client, ErrorBody> {
    const HINT: &str = "Open Teleport or specify a daemon with --socket <path>.";
    let path = socket.map_err(|e| ErrorBody::new(ErrorCode::Io, format!("{e}. {HINT}")))?;
    Client::connect_with_topics(&path, CLIENT_VERSION, topics)
        .await
        .map_err(|mut error| {
            if error.code == ErrorCode::Io {
                error.message.push_str(". ");
                error.message.push_str(HINT);
            }
            error
        })
}

pub(super) async fn connect(
    socket: Option<&Path>,
    required: Option<Capability>,
    topics: &[Topic],
) -> Result<Client, ErrorBody> {
    let client = match socket {
        Some(path) => Client::connect_with_topics(path, CLIENT_VERSION, topics).await?,
        #[cfg(target_os = "macos")]
        None => connect_managed(tp_ipc::service_socket(), topics).await?,
        #[cfg(not(target_os = "macos"))]
        None => {
            return Err(tp_contract::error::bad_request(
                "--socket <path> is required",
            ))
        }
    };
    let Some(required) = required else {
        return Ok(client);
    };
    if !client.hello().capabilities.contains(&required) {
        return Err(unsupported(format!(
            "The daemon does not support {}",
            capability_str(required)
        )));
    }
    Ok(client)
}

/// Accept only synchronous `Ok`. An `Accepted` response requires a later event.
pub(super) async fn request_ok(client: &Client, request: Request) -> Result<(), ErrorBody> {
    match client.request(request).await? {
        Response::Ok => Ok(()),
        _ => Err(unexpected("ok")),
    }
}

pub(super) fn unexpected(what: &str) -> ErrorBody {
    internal(format!("Unexpected response for {what}"))
}

/// Map each capability explicitly to its wire name. New variants require a decision at compile time.
/// Lowercasing Debug would turn SubscriptionFetch into subscriptionfetch instead of subscription_fetch.
pub(super) fn capability_str(capability: Capability) -> &'static str {
    match capability {
        Capability::ProxyMode => "proxy_mode",
        Capability::TunMode => "tun_mode",
        Capability::Stats => "stats",
        Capability::Probe => "probe",
        Capability::ProbeCache => "probe_cache",
        Capability::Subscriptions => "subscriptions",
        Capability::SubscriptionFetch => "subscription_fetch",
        Capability::NodeImport => "node_import",
        Capability::PortalDeletion => "portal_deletion",
        Capability::PortalSharing => "portal_sharing",
    }
}
