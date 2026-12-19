//! AF_UNIX integration tests using temporary directories, real bytes and real handshakes.
//! Call client.events() before triggering each event. The contract does not include replay.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;

use tp_contract::error::{bad_request, ErrorCode};
use tp_contract::model::{
    Capability, ConnectionView, DaemonHello, LogLevel, LogLine, RunMode, Stage, ALL_TOPICS,
};
use tp_contract::protocol::{Event, Frame, Outcome, Request, RequestId, Response};
use tp_contract::{MAX_FRAME_BYTES, PROTOCOL_VERSION};
use tp_ipc::{Client, Connection, Server};

/// Allocate one temporary directory per test and remove it before exit. No extra dependency is
/// needed.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("tp-ipc-{tag}-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        TempDir { path }
    }

    fn socket(&self) -> PathBuf {
        self.path.join("daemon.sock")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn hello(protocol_version: u32) -> DaemonHello {
    DaemonHello {
        daemon_version: "tp-testd 1.0".to_string(),
        protocol_version,
        capabilities: vec![Capability::ProxyMode, Capability::Stats],
        pid: std::process::id(),
        started_at_ms: 1,
        diagnostics: None,
    }
}

fn connected_view(since_ms: u64) -> ConnectionView {
    ConnectionView {
        stage: Stage::Connected,
        mode: Some(RunMode::Proxy),
        connected_since_ms: Some(since_ms),
        ..ConnectionView::default()
    }
}

fn log_event(message: &str) -> Event {
    Event::Log {
        line: LogLine {
            ts_ms: 1,
            level: LogLevel::Info,
            target: "tp-testd".to_string(),
            message: message.to_string(),
        },
    }
}

async fn expect_request(conn: &mut Connection) -> (RequestId, Request) {
    match conn.next_frame().await.unwrap() {
        Frame::Request { id, request } => (id, request),
        other => panic!("expected Request frame, got {other:?}"),
    }
}

/// Server fixture for hello then subscribe, following the tp-ipc::Client handshake order.
async fn serve_handshake(conn: &mut Connection, protocol_version: u32) {
    let (id, request) = expect_request(conn).await;
    assert!(
        matches!(request, Request::Hello { .. }),
        "first request must be hello"
    );
    conn.send(Frame::response(
        id,
        Outcome::ok(Response::Hello(hello(protocol_version))),
    ))
    .await
    .unwrap();

    let (id, request) = expect_request(conn).await;
    assert!(
        matches!(request, Request::Subscribe { .. }),
        "subscribe must follow hello"
    );
    conn.send(Frame::response(
        id,
        Outcome::ok(Response::Subscribed {
            topics: ALL_TOPICS.to_vec(),
        }),
    ))
    .await
    .unwrap();
}

#[tokio::test]
async fn late_subscription_receives_recovered_state_and_full_backlog_in_order() {
    const LAST_SEQ: u64 = tp_ipc::EVENT_BACKLOG as u64 + 1;
    let dir = TempDir::new("e2e");
    let server = Server::bind(&dir.socket()).await.unwrap();
    assert_eq!(server.path(), dir.socket().as_path());

    let srv = tokio::spawn(async move {
        let mut conn = server.accept().await.unwrap();
        serve_handshake(&mut conn, PROTOCOL_VERSION).await;

        let (id, request) = expect_request(&mut conn).await;
        assert_eq!(request, Request::Status);
        // A lagged subscriber can receive one recovered state followed by a full backlog.
        let state = Event::State {
            view: connected_view(77),
        };
        conn.send(Frame::event(1, state)).await.unwrap();
        for seq in 2..=LAST_SEQ {
            conn.send(Frame::event(seq, log_event(&format!("e{seq}"))))
                .await
                .unwrap();
        }
        // Sending the response last ensures the client reader queued the entire burst.
        conn.send(Frame::response(
            id,
            Outcome::ok(Response::Status(connected_view(77))),
        ))
        .await
        .unwrap();
        // Wait for EOF when the client closes.
        while conn.next_frame().await.is_ok() {}
    });

    let client = Client::connect_with_topics(&dir.socket(), "tp-test-cli/1.0", &[])
        .await
        .unwrap();
    assert_eq!(client.hello().daemon_version, "tp-testd 1.0");
    assert_eq!(client.hello().protocol_version, PROTOCOL_VERSION);

    // The client allocated its queue before it knew it would receive state events.
    let mut events = client.events();
    client
        .request(Request::Subscribe {
            topics: ALL_TOPICS.to_vec(),
        })
        .await
        .unwrap();
    let response = client.request(Request::Status).await.unwrap();
    assert_eq!(response, Response::Status(connected_view(77)));

    // Expect consecutive sequence numbers without a gap notice.
    assert_eq!(
        events.recv().await.unwrap(),
        Event::State {
            view: connected_view(77)
        }
    );
    for seq in 2..=LAST_SEQ {
        match events.recv().await {
            Ok(Event::Log { line }) => assert_eq!(line.message, format!("e{seq}")),
            other => panic!("event {seq} should be a log: {other:?}"),
        }
    }

    client.close().await;
    srv.await.unwrap();
}

#[tokio::test]
async fn daemon_rejecting_hello_propagates_error() {
    let dir = TempDir::new("hello-err");
    let server = Server::bind(&dir.socket()).await.unwrap();
    let sock = dir.socket();
    tokio::spawn(async move {
        let mut conn = server.accept().await.unwrap();
        let (id, _) = expect_request(&mut conn).await;
        conn.send(Frame::response(
            id,
            Outcome::error(bad_request("protocol version mismatch")),
        ))
        .await
        .unwrap();
    });

    let error = match Client::connect(&sock, "cli").await {
        Ok(_) => panic!("connect must fail when the daemon rejects hello"),
        Err(error) => error,
    };
    assert_eq!(error.code, ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn daemon_protocol_version_mismatch_is_rejected() {
    let dir = TempDir::new("ver");
    let server = Server::bind(&dir.socket()).await.unwrap();
    let sock = dir.socket();
    tokio::spawn(async move {
        let mut conn = server.accept().await.unwrap();
        let (id, _) = expect_request(&mut conn).await;
        // Reject an unknown daemon protocol version.
        conn.send(Frame::response(
            id,
            Outcome::ok(Response::Hello(hello(PROTOCOL_VERSION + 1))),
        ))
        .await
        .unwrap();
        while conn.next_frame().await.is_ok() {}
    });

    let error = match Client::connect(&sock, "cli").await {
        Ok(_) => panic!("protocol version mismatch must fail"),
        Err(error) => error,
    };
    assert_eq!(error.code, ErrorCode::InvalidRequest);
    assert!(
        error.message.contains("protocol version"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn closed_connection_wakes_in_flight_request_with_io() {
    let dir = TempDir::new("closed");
    let server = Server::bind(&dir.socket()).await.unwrap();
    let srv = tokio::spawn(async move {
        let mut conn = server.accept().await.unwrap();
        serve_handshake(&mut conn, PROTOCOL_VERSION).await;
        // Receive the request but disconnect without sending a response.
        let _ = expect_request(&mut conn).await;
        drop(conn);
    });

    let client = Client::connect(&dir.socket(), "cli").await.unwrap();
    let outcome =
        tokio::time::timeout(Duration::from_secs(5), client.request(Request::Status)).await;
    match outcome {
        Ok(Err(error)) => {
            assert_eq!(
                error.code,
                ErrorCode::Io,
                "expected Io after disconnect, got {error:?}"
            );
        }
        Ok(Ok(response)) => {
            panic!("closed connection returned an unexpected response: {response:?}")
        }
        Err(_) => panic!("pending request hung after peer disconnect instead of returning Io"),
    }
    srv.await.unwrap();
}

#[tokio::test]
async fn event_receivers_drain_then_close_after_daemon_exit() {
    let dir = TempDir::new("eof");
    let server = Server::bind(&dir.socket()).await.unwrap();
    let srv = tokio::spawn(async move {
        let mut conn = server.accept().await.unwrap();
        serve_handshake(&mut conn, PROTOCOL_VERSION).await;
        let (id, _) = expect_request(&mut conn).await;
        conn.send(Frame::event(1, log_event("last"))).await.unwrap();
        conn.send(Frame::response(
            id,
            Outcome::ok(Response::Ok { warning: None }),
        ))
        .await
        .unwrap();
    });
    let client = Client::connect(&dir.socket(), "cli").await.unwrap();
    let mut events = client.events();
    client.request(Request::Status).await.unwrap();
    srv.await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        assert_eq!(events.recv().await.unwrap(), log_event("last"));
        assert_eq!(
            events.recv().await,
            Err(tokio::sync::broadcast::error::RecvError::Closed)
        );
        assert_eq!(
            client.events().recv().await,
            Err(tokio::sync::broadcast::error::RecvError::Closed)
        );
        assert_eq!(
            client.request(Request::Status).await.unwrap_err().code,
            ErrorCode::Io
        );
    })
    .await
    .expect("event stream stayed open after the daemon closed the socket");
}

#[tokio::test]
async fn response_id_mismatch_is_internal() {
    let dir = TempDir::new("orphan");
    let server = Server::bind(&dir.socket()).await.unwrap();
    let srv = tokio::spawn(async move {
        let mut conn = server.accept().await.unwrap();
        serve_handshake(&mut conn, PROTOCOL_VERSION).await;
        let (id, _) = expect_request(&mut conn).await;
        // Send an incorrect response ID: the client must detect an internal protocol error.
        conn.send(Frame::response(
            id + 1000,
            Outcome::ok(Response::Ok { warning: None }),
        ))
        .await
        .unwrap();
        while conn.next_frame().await.is_ok() {}
    });

    let client = Client::connect(&dir.socket(), "cli").await.unwrap();
    let error = client.request(Request::Status).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Internal);
    client.close().await;
    srv.await.unwrap();
}

#[tokio::test]
async fn event_seq_gap_is_reported_as_notice() {
    let dir = TempDir::new("gap");
    let server = Server::bind(&dir.socket()).await.unwrap();
    let srv = tokio::spawn(async move {
        let mut conn = server.accept().await.unwrap();
        serve_handshake(&mut conn, PROTOCOL_VERSION).await;
        let (id, _) = expect_request(&mut conn).await;
        conn.send(Frame::response(
            id,
            Outcome::ok(Response::Status(connected_view(1))),
        ))
        .await
        .unwrap();
        // Skip sequence 2 so the client must report the gap before event 3.
        conn.send(Frame::event(1, log_event("a"))).await.unwrap();
        conn.send(Frame::event(3, log_event("c"))).await.unwrap();
        while conn.next_frame().await.is_ok() {}
    });

    let client = Client::connect(&dir.socket(), "cli").await.unwrap();
    let mut events = client.events();
    let _ = client.request(Request::Status).await.unwrap();

    match events.recv().await {
        Ok(Event::Log { line }) => assert_eq!(line.message, "a"),
        other => panic!("unexpected first event: {other:?}"),
    }
    match events.recv().await {
        Ok(Event::Notice { notice }) => {
            assert_eq!(notice.code, ErrorCode::Internal);
            assert!(notice.message.contains("sequence"), "{}", notice.message);
        }
        other => panic!("expected a gap notice, got {other:?}"),
    }
    match events.recv().await {
        Ok(Event::Log { line }) => assert_eq!(line.message, "c"),
        other => panic!("unexpected third event: {other:?}"),
    }

    client.close().await;
    srv.await.unwrap();
}

#[tokio::test]
async fn oversized_incoming_frame_is_rejected_at_the_server() {
    let dir = TempDir::new("big");
    let server = Server::bind(&dir.socket()).await.unwrap();
    let sock = dir.socket();
    tokio::spawn(async move {
        let mut stream = UnixStream::connect(&sock).await.unwrap();
        let mut bytes = (MAX_FRAME_BYTES + 1).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"{}");
        stream.write_all(&bytes).await.unwrap();
        stream.flush().await.unwrap();
    });

    let mut conn = server.accept().await.unwrap();
    let error = conn.next_frame().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
}

#[tokio::test]
async fn bind_replaces_stale_socket_file_only() {
    let dir = TempDir::new("stale");
    let sock = dir.socket();
    {
        let server = Server::bind(&sock).await.unwrap();
        drop(server);
    }
    assert!(
        sock.exists(),
        "dropping the listener must leave a stale socket for this test"
    );
    let server = Server::bind(&sock)
        .await
        .expect("must remove stale socket and rebind");
    assert_eq!(server.path(), sock.as_path());
}

#[tokio::test]
async fn bind_refuses_to_delete_non_socket_file() {
    let dir = TempDir::new("regular");
    let sock = dir.socket();
    std::fs::write(&sock, b"important user data").unwrap();
    let error = Server::bind(&sock)
        .await
        .err()
        .expect("a regular file at the socket path must be rejected");
    assert_eq!(error.code, ErrorCode::Io);
    assert_eq!(std::fs::read(&sock).unwrap(), b"important user data");
}

#[tokio::test]
async fn next_frame_is_cancel_safe_across_select_branches() {
    let dir = TempDir::new("cancel");
    let server = Server::bind(&dir.socket()).await.unwrap();
    let mut stream = UnixStream::connect(&dir.socket()).await.unwrap();
    let mut conn = server.accept().await.unwrap();

    // Send the header and only the first half of the payload.
    let frame = tp_ipc::encode(&Frame::request(1, Request::Status)).unwrap();
    let (header, body) = frame.split_at(4);
    let split = body.len() / 2;
    stream.write_all(header).await.unwrap();
    stream.write_all(&body[..split]).await.unwrap();
    stream.flush().await.unwrap();

    // The other select branch cancels next_frame before the rest of the payload arrives.
    tokio::select! {
        result = conn.next_frame() => panic!("incomplete frame was accepted: {result:?}"),
        _ = tokio::time::timeout(Duration::from_millis(50), std::future::pending::<()>()) => {}
    }

    // Send the remaining bytes. The next call must resume with the buffered prefix and partial
    // payload intact.
    stream.write_all(&body[split..]).await.unwrap();
    stream.flush().await.unwrap();

    match conn.next_frame().await.unwrap() {
        Frame::Request { id, request } => {
            assert_eq!(id, 1);
            assert_eq!(request, Request::Status);
        }
        other => panic!("incorrect frame after cancellation: {other:?}"),
    }
}

/// Check that one task can receive and push events using the published Connection API. Creating
/// next_frame inside select allows branch bodies to call conn.send().
#[tokio::test]
async fn one_task_can_recv_requests_and_push_events_with_select() {
    let dir = TempDir::new("select");
    let server = Server::bind(&dir.socket()).await.unwrap();
    let sock = dir.socket();
    let srv = tokio::spawn(async move {
        let mut conn = server.accept().await.unwrap();
        serve_handshake(&mut conn, PROTOCOL_VERSION).await;

        let (push_tx, mut push_rx) = tokio::sync::mpsc::channel::<Frame>(4);
        loop {
            tokio::select! {
                incoming = conn.next_frame() => match incoming {
                    Ok(Frame::Request { id, request }) => {
                        let outcome = match request {
                            Request::Status => Outcome::ok(Response::Status(connected_view(9))),
                            other => Outcome::error(bad_request(format!("unsupported request in test fixture: {other:?}"))),
                        };
                        conn.send(Frame::response(id, outcome)).await.unwrap();
                        // Queue an event after the request so select must service the event branch.
                        for seq in 1..=3 {
                            push_tx
                                .send(Frame::event(seq, log_event(&format!("p{seq}"))))
                                .await
                                .unwrap();
                        }
                    }
                    Ok(_) => {}
                    Err(_) => break,
                },
                Some(frame) = push_rx.recv() => {
                    conn.send(frame).await.unwrap();
                }
            }
        }
    });

    let client = Client::connect(&sock, "cli").await.unwrap();
    let mut events = client.events();
    let response = client.request(Request::Status).await.unwrap();
    assert_eq!(response, Response::Status(connected_view(9)));
    for seq in 1..=3 {
        match events.recv().await {
            Ok(Event::Log { line }) => assert_eq!(line.message, format!("p{seq}")),
            other => panic!("unexpected event {seq}: {other:?}"),
        }
    }
    client.close().await;
    srv.await.unwrap();
}
