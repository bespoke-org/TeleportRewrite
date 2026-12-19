use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

use tokio::sync::broadcast;
#[cfg(target_os = "macos")]
use tp_contract::error::ErrorCode;
use tp_contract::error::{internal, ErrorBody};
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

pub(super) enum Handshake<'a> {
    Standard(&'a [Topic]),
    Diagnostics,
}

impl Handshake<'_> {
    async fn open(self, path: &Path) -> Result<Client, ErrorBody> {
        match self {
            Self::Standard(topics) => {
                Client::connect_with_topics(path, CLIENT_VERSION, topics).await
            }
            Self::Diagnostics => Client::connect_for_diagnostics(path, CLIENT_VERSION).await,
        }
    }

    pub(super) async fn connect(self, socket: Option<&Path>) -> Result<Client, ErrorBody> {
        match socket {
            Some(path) if crate::args::is_sensitive(&path.to_string_lossy()) => Err(
                tp_contract::error::bad_request("Expected a local socket path"),
            ),
            Some(path) => self.open(path).await,
            #[cfg(target_os = "macos")]
            None => self.connect_managed(tp_ipc::service_socket()).await,
            #[cfg(not(target_os = "macos"))]
            None => Err(tp_contract::error::bad_request(
                "--socket <path> is required",
            )),
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) async fn connect_managed(
        self,
        socket: std::io::Result<PathBuf>,
    ) -> Result<Client, ErrorBody> {
        const HINT: &str = "Open Teleport or specify a daemon with --socket <path>.";
        let path = socket.map_err(|e| ErrorBody::new(ErrorCode::Io, format!("{e}. {HINT}")))?;
        self.open(&path).await.map_err(|mut error| {
            if error.code == ErrorCode::Io {
                error.message.push_str(". ");
                error.message.push_str(HINT);
            }
            error
        })
    }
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
