use super::{Command, Handle};
use crate::Shared;
use tokio::sync::oneshot;
use tp_contract::error::{conflict, internal, ErrorBody};
use tp_contract::protocol::Response;

pub(super) fn busy() -> ErrorBody {
    conflict("Wait for the connection change to finish, then try again.")
        .with_detail(serde_json::json!({"reason":"routing_busy"}))
}

impl Handle {
    pub(crate) async fn routing_snapshot(&self) -> Result<Response, ErrorBody> {
        let (tx, rx) = oneshot::channel();
        self.send(Command::Snapshot(tx)).await?;
        rx.await
            .map_err(|_| internal("Session stopped before reading routing"))?
    }
}

pub(super) async fn snapshot(shared: &Shared, reply: Reply<Response>, unconfirmed: bool) {
    let catalog = shared.catalog.lock().await;
    let sources = catalog.routing_sources();
    let local = shared.settings.lock().await.local_rules.clone();
    drop(catalog);
    let _ = reply.send(Ok(crate::ipc::routing_snapshot(
        sources,
        local,
        unconfirmed,
    )));
}

pub(super) type Reply<T> = oneshot::Sender<Result<T, ErrorBody>>;
