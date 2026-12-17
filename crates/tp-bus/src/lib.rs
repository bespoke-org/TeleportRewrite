//! tp-bus: in-process event broadcasts and a watch channel for the connection view.
//!
//! IPC numbers events after filtering, so an overflow here leaves no gap on the wire.
//! Preserve individual transitions normally and recover the latest view on lag.

use tokio::sync::{broadcast, watch};
use tp_contract::model::{ConnectionView, Topic};
use tp_contract::protocol::Event;

/// One bounded event queue and the latest connection view shared by all subscribers.
pub struct Bus {
    events: broadcast::Sender<Event>,
    connection: watch::Sender<ConnectionView>,
}

impl Bus {
    /// Keep at least one event because a zero-capacity broadcast channel would panic.
    pub fn new(capacity: usize) -> Bus {
        let (events, _) = broadcast::channel(capacity.max(1));
        let (connection, _) = watch::channel(ConnectionView::default());
        Bus { events, connection }
    }

    /// Publish the snapshot and transition together so a subscriber recovering from
    /// overflow sees both on the same side of its queue boundary.
    pub fn publish(&self, event: Event) {
        if let Event::State { view } = event {
            self.connection.send_modify(|current| {
                *current = view.clone();
                let _ = self.events.send(Event::State { view });
            });
        } else {
            let _ = self.events.send(event);
        }
    }

    /// Subscribe to the listed topics. An empty list subscribes to nothing.
    pub fn subscribe(&self, topics: &[Topic]) -> EventStream {
        EventStream {
            // Start watching first so a state published during subscription can be recovered.
            connection: topics
                .contains(&Topic::State)
                .then(|| self.watch_connection()),
            receiver: self.events.subscribe(),
            topics: topics.to_vec(),
            backlog: 0,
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
    backlog: usize,
}

impl EventStream {
    /// Receive the next event matching this subscription, discarding events for other topics.
    pub async fn recv(&mut self) -> Option<Event> {
        loop {
            match self.receiver.recv().await {
                Ok(event) => {
                    if self.backlog > 0 {
                        self.backlog -= 1;
                        if matches!(event, Event::State { .. }) {
                            continue;
                        }
                    }
                    if self.topics.contains(&event.topic()) {
                        return Some(event);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(dropped)) => {
                    tracing::warn!(dropped, "Subscriber fell behind and missed bus events");
                    if let Some(connection) = &mut self.connection {
                        // Hold the view until we count the queued events. Only their states
                        // are superseded. Logs, probes and notices keep their original order.
                        let view = connection.borrow_and_update();
                        self.backlog = self.receiver.len();
                        // Repeated overflow without a new state must make progress on other topics.
                        if view.has_changed() {
                            return Some(Event::State { view: view.clone() });
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}
