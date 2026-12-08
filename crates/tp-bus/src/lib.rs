//! tp-bus: in-process event broadcasts and a watch channel for the connection view.
//!
//! Owner: backend-1. See docs/architecture/00-CONTRACT-FREEZE.md for the division of responsibilities.
//!
//! Callbacks couple publishers to subscribers. The same daemon state change can interest IPC clients, the
//! CLI, and future local subscribers. Synchronous callbacks would also let one slow consumer block the
//! daemon. Broadcast lets a slow consumer miss frames without blocking publishers. IPC clients can detect
//! gaps in `Event.seq`.
//!
//! The bus forwards events without interpreting their contents.

use tokio::sync::{broadcast, watch};
use tp_contract::model::{ConnectionView, Topic};
use tp_contract::protocol::Event;

/// The daemon shares a single in-process bus via `Arc<Bus>`.
pub struct Bus {
    events: broadcast::Sender<Event>,
    connection: watch::Sender<ConnectionView>,
}

impl Bus {
    /// `capacity` limits the frame buffer per subscriber. Clamp it to at least one frame to avoid creating
    /// a zero-capacity channel, which would panic.
    pub fn new(capacity: usize) -> Bus {
        let (events, _) = broadcast::channel(capacity.max(1));
        let (connection, _) = watch::channel(ConnectionView::default());
        Bus { events, connection }
    }

    /// Publish an event. A send failure just means there are no subscribers and leaves state unchanged.
    pub fn publish(&self, event: Event) {
        let _ = self.events.send(event);
    }

    /// Subscribe to the listed topics. An empty list subscribes to nothing.
    pub fn subscribe(&self, topics: &[Topic]) -> EventStream {
        EventStream { receiver: self.events.subscribe(), topics: topics.to_vec() }
    }

    /// Update the current connection view. `send_replace` also updates the value with no watchers, so
    /// `connection()` always returns the latest snapshot.
    pub fn set_connection(&self, view: ConnectionView) {
        let _ = self.connection.send_replace(view);
    }

    /// Read the current connection view. Use [`Bus::watch_connection`] to await changes.
    pub fn connection(&self) -> ConnectionView {
        self.connection.borrow().clone()
    }

    /// Watch connection changes. A slow watcher receives the latest value, which is what the UI needs.
    pub fn watch_connection(&self) -> watch::Receiver<ConnectionView> {
        self.connection.subscribe()
    }
}

/// A subscription. `None` means the bus was dropped during shutdown. With no event available, `recv` waits.
pub struct EventStream {
    receiver: broadcast::Receiver<Event>,
    topics: Vec<Topic>,
}

impl EventStream {
    /// Receive the next event matching this subscription, discarding events for other topics.
    pub async fn recv(&mut self) -> Option<Event> {
        loop {
            match self.receiver.recv().await {
                Ok(event) if self.topics.contains(&event.topic()) => return Some(event),
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Lagged(dropped)) => {
                    // The subscriber fell behind. Report how many frames it missed without inventing a
                    // replacement event.
                    tracing::warn!(dropped, "Subscriber fell behind and missed bus events");
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}
