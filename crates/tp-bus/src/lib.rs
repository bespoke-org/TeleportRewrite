//! tp-bus: in-process event broadcasts and a watch channel for the connection view.
//!
//! IPC numbers events after filtering, so an overflow here leaves no gap on the wire.
//! Preserve individual transitions normally and recover the latest view on lag.

use std::sync::{Arc, Mutex};

use tokio::sync::{broadcast, watch};
use tp_contract::model::{ConnectionView, Topic};
use tp_contract::protocol::Event;

/// One bounded event queue and the latest connection view shared by all subscribers.
pub struct Bus {
    events: broadcast::Sender<Event>,
    connection: watch::Sender<ConnectionView>,
    positions: Arc<Mutex<Positions>>,
}

// Count every topic before filtering. The mutex keeps positions in broadcast order
// across publishers and gives new subscribers an exact starting position.
#[derive(Default)]
struct Positions {
    published: u64,
    last_state: u64,
}

impl Bus {
    /// Keep at least one event because a zero-capacity broadcast channel would panic.
    pub fn new(capacity: usize) -> Bus {
        let (events, _) = broadcast::channel(capacity.max(1));
        let (connection, _) = watch::channel(ConnectionView::default());
        Bus {
            events,
            connection,
            positions: Arc::default(),
        }
    }

    pub fn publish(&self, event: Event) {
        if let Event::State { view } = event {
            // Both publish and recovery lock the view before the positions, so
            // the snapshot always matches the recorded state position.
            self.connection.send_modify(|current| {
                *current = view.clone();
                self.broadcast(Event::State { view });
            });
        } else {
            self.broadcast(event);
        }
    }

    fn broadcast(&self, event: Event) {
        let mut positions = self.positions.lock().unwrap();
        positions.published += 1;
        if matches!(event, Event::State { .. }) {
            positions.last_state = positions.published;
        }
        let _ = self.events.send(event);
    }

    /// Subscribe to the listed topics. An empty list subscribes to nothing.
    pub fn subscribe(&self, topics: &[Topic]) -> EventStream {
        let connection = topics
            .contains(&Topic::State)
            .then(|| self.watch_connection());
        let positions = self.positions.lock().unwrap();
        EventStream {
            receiver: self.events.subscribe(),
            topics: topics.to_vec(),
            connection,
            positions: self.positions.clone(),
            consumed: positions.published,
        }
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
    connection: Option<watch::Receiver<ConnectionView>>,
    positions: Arc<Mutex<Positions>>,
    consumed: u64,
}

impl EventStream {
    /// Receive the next event matching this subscription, discarding events for other topics.
    pub async fn recv(&mut self) -> Option<Event> {
        loop {
            match self.receiver.recv().await {
                Ok(event) => {
                    self.consumed += 1;
                    if self.topics.contains(&event.topic()) {
                        return Some(event);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(dropped)) => {
                    tracing::warn!(dropped, "Subscriber fell behind and missed bus events");
                    let before = self.consumed;
                    self.consumed += dropped;
                    if let Some(connection) = &self.connection {
                        // A newer state still in the queue must not jump ahead of
                        // earlier transitions, even if an unrelated log was lost.
                        let view = connection.borrow();
                        let last_state = self.positions.lock().unwrap().last_state;
                        if before < last_state && last_state <= self.consumed {
                            return Some(Event::State { view: view.clone() });
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}
