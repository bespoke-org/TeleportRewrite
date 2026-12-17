//! Test topic filtering, multiple subscribers, view updates, and shutdown.

use std::time::Duration;

use tp_bus::Bus;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{
    ConnectionView, LogLevel, LogLine, NodeId, Notice, NoticeSeverity, ProbeResult, Stage, Topic,
};
use tp_contract::protocol::Event;

fn log_event(message: &str) -> Event {
    Event::Log {
        line: LogLine {
            ts_ms: 1,
            level: LogLevel::Info,
            target: "tp-bus-test".to_string(),
            message: message.to_string(),
        },
    }
}

fn connected_view(since_ms: u64) -> ConnectionView {
    ConnectionView {
        stage: Stage::Connected,
        connected_since_ms: Some(since_ms),
        ..ConnectionView::default()
    }
}

#[tokio::test]
async fn subscribe_delivers_only_subscribed_topics() {
    let bus = Bus::new(16);
    let mut logs = bus.subscribe(&[Topic::Log]);
    let mut states = bus.subscribe(&[Topic::State]);

    bus.publish(Event::State {
        view: connected_view(1),
    });
    bus.publish(log_event("hello"));

    match states.recv().await {
        Some(Event::State { view }) => assert_eq!(view.stage, Stage::Connected),
        other => panic!("State subscriber received {other:?}"),
    }
    match logs.recv().await {
        Some(Event::Log { line }) => assert_eq!(line.message, "hello"),
        other => panic!("Log subscriber received {other:?}"),
    }
}

#[tokio::test]
async fn empty_subscription_receives_nothing() {
    let bus = Bus::new(8);
    let mut nothing = bus.subscribe(&[]);
    bus.publish(log_event("ignored"));
    let got = tokio::time::timeout(Duration::from_millis(50), nothing.recv()).await;
    assert!(
        got.is_err(),
        "a subscription with no topics must receive no events"
    );
}

#[tokio::test]
async fn every_subscriber_gets_its_own_copy() {
    let bus = Bus::new(8);
    let mut a = bus.subscribe(&[Topic::Log]);
    let mut b = bus.subscribe(&[Topic::Log]);
    bus.publish(log_event("fanout"));

    for stream in [&mut a, &mut b] {
        match stream.recv().await {
            Some(Event::Log { line }) => assert_eq!(line.message, "fanout"),
            other => panic!("subscriber received {other:?}"),
        }
    }
}

#[tokio::test]
async fn publish_without_subscribers_is_not_an_error() {
    let bus = Bus::new(4);
    bus.publish(log_event("nobody listening"));
    bus.publish(Event::State {
        view: connected_view(3),
    });
}

#[tokio::test]
async fn connection_view_updates_even_without_watchers() {
    let bus = Bus::new(4);
    assert_eq!(bus.connection().stage, Stage::Disconnected);
    bus.publish(Event::State {
        view: connected_view(42),
    });
    // Updates must survive the absence of watchers, or connection() returns a stale snapshot.
    assert_eq!(bus.connection(), connected_view(42));
}

#[tokio::test]
async fn watch_connection_notifies_on_change() {
    let bus = Bus::new(8);
    let mut rx = bus.watch_connection();
    assert_eq!(*rx.borrow(), ConnectionView::default());

    bus.publish(Event::State {
        view: connected_view(7),
    });
    rx.changed().await.unwrap();
    assert_eq!(*rx.borrow(), connected_view(7));
    assert_eq!(bus.connection(), connected_view(7));
}

#[tokio::test]
async fn dropping_bus_closes_streams() {
    let bus = Bus::new(4);
    let mut stream = bus.subscribe(&[Topic::Log]);
    drop(bus);
    assert!(
        stream.recv().await.is_none(),
        "recv must return None after the bus closes"
    );
}

#[tokio::test]
async fn slow_subscriber_loses_frames_but_keeps_working() {
    // With capacity 1, publishing five events without reading forces a gap. The subscriber must still
    // receive the newest event.
    let bus = Bus::new(1);
    let mut stream = bus.subscribe(&[Topic::Log]);
    for i in 0..5 {
        bus.publish(log_event(&format!("m{i}")));
    }
    match stream.recv().await {
        Some(Event::Log { line }) => assert_eq!(line.message, "m4"),
        other => panic!("slow subscriber expected the latest frame, got {other:?}"),
    }
}

fn state(stage: Stage) -> Event {
    Event::State {
        view: ConnectionView {
            stage,
            ..Default::default()
        },
    }
}

fn failed_attempt() -> Event {
    Event::State {
        view: ConnectionView {
            last_error: Some(ErrorBody::new(
                ErrorCode::DatapathUnavailable,
                "startup failed",
            )),
            ..Default::default()
        },
    }
}

#[tokio::test]
async fn dropping_a_log_preserves_startup_and_cancellation() {
    let bus = Bus::new(4);
    let mut states = bus.subscribe(&[Topic::State]);
    let mut mixed = bus.subscribe(&[Topic::State, Topic::Log]);
    bus.publish(log_event("dropped"));
    bus.publish(state(Stage::Connecting));
    bus.publish(log_event("startup"));
    bus.publish(state(Stage::Disconnecting));
    bus.publish(state(Stage::Disconnected));
    drop(bus);

    // The CLI ignores a clean disconnect until it has seen the attempt start.
    for stage in [Stage::Connecting, Stage::Disconnecting, Stage::Disconnected] {
        assert_eq!(states.recv().await, Some(state(stage)));
        assert_eq!(mixed.recv().await, Some(state(stage)));
        if stage == Stage::Connecting {
            assert_eq!(mixed.recv().await, Some(log_event("startup")));
        }
    }
    assert_eq!(states.recv().await, None);
    assert_eq!(mixed.recv().await, None);
}

#[tokio::test]
async fn a_successful_retry_cannot_overtake_a_retained_failure() {
    let bus = Bus::new(4);
    let mut stream = bus.subscribe(&[Topic::State, Topic::Notice]);
    let notice = Event::Notice {
        notice: Notice {
            severity: NoticeSeverity::Error,
            code: ErrorCode::DatapathUnavailable,
            message: "startup failed".into(),
            at_ms: 1,
        },
    };
    bus.publish(log_event("dropped"));
    bus.publish(failed_attempt());
    bus.publish(notice.clone());
    bus.publish(state(Stage::Connecting));
    bus.publish(state(Stage::Connected));
    drop(bus);

    assert_eq!(stream.recv().await, Some(failed_attempt()));
    assert_eq!(stream.recv().await, Some(notice));
    assert_eq!(stream.recv().await, Some(state(Stage::Connecting)));
    assert_eq!(stream.recv().await, Some(state(Stage::Connected)));
    assert_eq!(stream.recv().await, None);
}

#[tokio::test]
async fn log_overflow_does_not_repeat_an_already_delivered_failure() {
    let bus = Bus::new(1);
    let mut stream = bus.subscribe(&[Topic::State]);
    bus.publish(failed_attempt());
    assert_eq!(stream.recv().await, Some(failed_attempt()));
    bus.publish(log_event("old"));
    bus.publish(log_event("new"));
    drop(bus);
    assert_eq!(stream.recv().await, None);
}

#[tokio::test]
async fn only_the_subscriber_that_missed_the_state_recovers_it() {
    let bus = Bus::new(2);
    let mut slow = bus.subscribe(&[Topic::State, Topic::Probe]);
    let mut fast = bus.subscribe(&[Topic::State]);
    let mut probes = bus.subscribe(&[Topic::Probe]);
    bus.publish(log_event("filtered"));
    bus.publish(state(Stage::Connecting));
    assert_eq!(fast.recv().await, Some(state(Stage::Connecting)));
    bus.publish(failed_attempt());
    assert_eq!(fast.recv().await, Some(failed_attempt()));
    // Both subscribers lose this log. Only the slow one also loses the failure.
    bus.publish(log_event("dropped"));
    let probe = Event::Probe {
        result: ProbeResult::measured(NodeId::new("one"), 42, 1),
    };
    bus.publish(probe.clone());
    bus.publish(log_event("new"));
    drop(bus);

    assert_eq!(slow.recv().await, Some(failed_attempt()));
    assert_eq!(slow.recv().await, Some(probe.clone()));
    assert_eq!(slow.recv().await, None);
    assert_eq!(fast.recv().await, None);
    assert_eq!(probes.recv().await, Some(probe));
    assert_eq!(probes.recv().await, None);
}

#[tokio::test]
async fn repeated_lag_does_not_starve_retained_events() {
    let bus = Bus::new(2);
    let mut stream = bus.subscribe(&[Topic::State, Topic::Log]);
    let latest = Event::State {
        view: connected_view(1),
    };
    bus.publish(latest.clone());
    bus.publish(log_event("old"));
    bus.publish(log_event("retained"));
    assert_eq!(stream.recv().await, Some(latest));

    // The ring was full when we returned the snapshot, so this causes another overflow.
    bus.publish(log_event("new"));
    drop(bus);
    assert_eq!(stream.recv().await, Some(log_event("retained")));
    assert_eq!(stream.recv().await, Some(log_event("new")));
    assert_eq!(stream.recv().await, None);
}

#[tokio::test]
async fn log_overflow_does_not_replay_state_from_before_subscription() {
    let bus = Bus::new(1);
    bus.publish(Event::State {
        view: connected_view(1),
    });
    let mut stream = bus.subscribe(&[Topic::State, Topic::Log]);
    bus.publish(log_event("old"));
    bus.publish(log_event("new"));
    drop(bus);
    assert_eq!(stream.recv().await, Some(log_event("new")));
    assert_eq!(stream.recv().await, None);
}
