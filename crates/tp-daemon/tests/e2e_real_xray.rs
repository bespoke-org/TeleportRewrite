//! End-to-end test with an HTTP origin, Xray server, daemon and SOCKS5 request.
//! The origin uses a real socket, VLESS and Hysteria 2 run over loopback, the daemon speaks AF_UNIX IPC, and
//! StatsService provides the byte counts. Xray health transitions are observed over SOCKS.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::broadcast::error::RecvError;
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{
    Capability, ConnectionView, LocalKind, LocalRule, LogLevel, NodeId, NodeSource, NodeView,
    ProbeResult, ProviderSource, Route, RuleKind, RuleOrigin, RunMode, SettingsPatch, Stage,
    SubscriptionId, SubscriptionUsage, SubscriptionView,
};
use tp_contract::protocol::{Event, PortalTarget, Request, Response};
use tp_daemon::{Daemon, DaemonConfig};
use tp_xray::DatapathSpec;

mod mixed_feed;

/// Return 64 KiB to span multiple Xray copies and verify the full count.
const PAYLOAD_LEN: usize = 64 * 1024;

/// Timeout for connecting or switching nodes.
const CONNECT_DEADLINE: Duration = Duration::from_secs(15);
/// Disconnect timeout.
const STOP_DEADLINE: Duration = Duration::from_secs(10);
/// Probe timeout.
const PROBE_DEADLINE: Duration = Duration::from_secs(30);

/// Synthetic node credentials for disposable loopback instances.
const UUID_1: &str = "11111111-1111-1111-1111-111111111111";
const UUID_2: &str = "22222222-2222-2222-2222-222222222222";

/// Honor explicit test binaries. With no override, pass the same bare name as the daemon CLI so
/// the connection and probe exercise PATH lookup with a real Xray process.
fn xray_bin() -> PathBuf {
    std::env::var_os("TP_XRAY_BIN")
        .or_else(|| std::env::var_os("XRAY_BIN"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("xray"))
}

// Keep IPC and Xray socket paths short even on macOS.
fn private_dir(tag: &str) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .prefix(tag)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap()
}

fn temp_dir(tag: &str) -> PathBuf {
    private_dir(tag).keep()
}

fn expected_payload() -> Vec<u8> {
    (0..PAYLOAD_LEN).map(|i| (i % 251) as u8).collect()
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Local HTTP origin with a deterministic payload and Connection: close.
async fn start_origin() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind origin");
    let addr = listener.local_addr().expect("origin address");
    let body = Arc::new(expected_payload());
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let body = Arc::clone(&body);
            tokio::spawn(async move {
                // Read through the GET request headers.
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    match socket.read(&mut chunk).await {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&body).await;
                let _ = socket.flush().await;
            });
        }
    });
    (addr, handle)
}

/// Small subscription HTTP server using std::net::TcpListener and a thread.
/// The daemon fetches through /usr/bin/curl. A separate OS thread lets the test count requests
/// independently from Tokio: a count of two proves refresh fetched the body again. The test assumes
/// curl has no http_proxy configured, as in upstream CI, and exercises the production request
/// without adding --noproxy.
fn start_subscription_server(body: String) -> (SocketAddr, Arc<AtomicUsize>) {
    subscription_responses(move |_| format!("200 OK\r\n\r\n{body}"))
}

fn subscription_responses(
    response: impl Fn(usize) -> String + Send + 'static,
) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind subscription origin");
    let addr = listener.local_addr().expect("subscription origin address");
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);
    std::thread::spawn(move || {
        use std::io::{Read, Write};

        for stream in listener.incoming() {
            let Ok(mut socket) = stream else { break };
            // Read the request headers to confirm arrival.
            let mut head = Vec::new();
            let mut chunk = [0u8; 512];
            loop {
                match socket.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        head.extend_from_slice(&chunk[..n]);
                        if head.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let index = counter.fetch_add(1, Ordering::SeqCst);
            let _ = write!(socket, "HTTP/1.1 {}", response(index));
            let _ = socket.flush();
        }
    });
    (addr, hits)
}

// Keep the SOCKS association open while using the UDP relay it assigned.
async fn udp_round_trip(socks: SocketAddr, origin: &UdpSocket) {
    udp_round_trip_to(socks, origin, origin.local_addr().unwrap().port()).await;
}

async fn send_udp(socks: SocketAddr, port: u16) -> (TcpStream, UdpSocket) {
    let mut control = socks_session(socks).await;
    control
        .write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();
    let mut reply = [0; 10];
    control.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply[..4], &[5, 0, 0, 1]);
    let relay = (socks.ip(), u16::from_be_bytes([reply[8], reply[9]]));
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut packet = vec![0, 0, 0, 1, 127, 0, 0, 1];
    packet.extend_from_slice(&port.to_be_bytes());
    packet.extend_from_slice(b"ping");
    client.send_to(&packet, relay).await.unwrap();
    (control, client)
}

async fn udp_round_trip_to(socks: SocketAddr, origin: &UdpSocket, port: u16) {
    let (_control, client) = send_udp(socks, port).await;
    let mut buf = [0; 128];
    let (len, peer) = origin.recv_from(&mut buf).await.unwrap();
    assert_eq!(&buf[..len], b"ping");
    origin.send_to(b"pong", peer).await.unwrap();
    let (len, _) = client.recv_from(&mut buf).await.unwrap();
    assert_eq!(&buf[10..len], b"pong");
}

async fn socks_session(socks: SocketAddr) -> TcpStream {
    let mut stream = TcpStream::connect(socks)
        .await
        .expect("connect to daemon SOCKS listener");
    stream.set_nodelay(true).expect("nodelay");

    // 1. Negotiate unauthenticated SOCKS.
    stream
        .write_all(&[0x05, 0x01, 0x00])
        .await
        .expect("write greeting");
    let mut greeting = [0u8; 2];
    stream
        .read_exact(&mut greeting)
        .await
        .expect("read greeting reply");
    assert_eq!(
        greeting,
        [0x05, 0x00],
        "daemon SOCKS listener must accept unauthenticated connections"
    );

    stream
}

/// Perform a SOCKS5 handshake and CONNECT, then return the HTTP response body.
async fn socks5_get(socks: SocketAddr, host: &str, port: u16, path: &str) -> Vec<u8> {
    let mut stream = socks_session(socks).await;
    // 2. CONNECT to the origin on 127.0.0.1.
    let ip: std::net::Ipv4Addr = host.parse().expect("test uses IPv4 only");
    let mut request = vec![0x05, 0x01, 0x00, 0x01];
    request.extend_from_slice(&ip.octets());
    request.extend_from_slice(&port.to_be_bytes());
    stream.write_all(&request).await.expect("write CONNECT");
    let mut head = [0u8; 4];
    stream
        .read_exact(&mut head)
        .await
        .expect("read CONNECT reply");
    assert_eq!(head[1], 0x00, "CONNECT must succeed (reply={})", head[1]);
    match head[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream.read_exact(&mut skip).await.expect("BND.ADDR");
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream.read_exact(&mut skip).await.expect("BND.ADDR");
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await.expect("BND.ADDR length");
            let mut skip = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut skip).await.expect("BND.ADDR");
        }
        other => panic!("unknown address type {other}"),
    }

    http_get(stream, host, path).await
}

async fn http_get(mut stream: TcpStream, host: &str, path: &str) -> Vec<u8> {
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    let mut all = Vec::new();
    stream
        .read_to_end(&mut all)
        .await
        .expect("read response body");
    let split = all
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("response must contain an HTTP header terminator");
    all[split + 4..].to_vec()
}

/// Return on the first event matching the stage, bounded by the deadline.
async fn wait_for_stage(
    events: &mut tokio::sync::broadcast::Receiver<Event>,
    want: Stage,
    deadline: Duration,
) -> ConnectionView {
    wait_for_state(
        events,
        &format!("{want:?}"),
        move |view| view.stage == want,
        deadline,
    )
    .await
}

/// Wait for a state event matching a predicate.
/// Status can enqueue a State event with current statistics. After a node switch, matching
/// Connected alone could accept the previous session's queued event.
async fn wait_for_state<F>(
    events: &mut tokio::sync::broadcast::Receiver<Event>,
    what: &str,
    predicate: F,
    deadline: Duration,
) -> ConnectionView
where
    F: Fn(&ConnectionView) -> bool,
{
    let wait = async {
        loop {
            match events.recv().await {
                Ok(Event::State { view }) => {
                    eprintln!(
                        "[e2e] State stage={:?} phase={:?} pid={:?} stats={:?} last_error={:?}",
                        view.stage, view.phase, view.datapath.pid, view.stats, view.last_error
                    );
                    if predicate(&view) {
                        return view;
                    }
                }
                Ok(Event::Log { line }) => eprintln!("[e2e][{}] {}", line.target, line.message),
                Ok(Event::Probe { result }) => eprintln!("[e2e] Probe {result:?}"),
                Ok(Event::Notice { notice }) => {
                    eprintln!("[e2e] Notice {} {}", notice.code, notice.message)
                }
                Err(RecvError::Lagged(skipped)) => eprintln!("[e2e] Missed {skipped} events"),
                Err(RecvError::Closed) => panic!("Event channel closed"),
            }
        }
    };
    match tokio::time::timeout(deadline, wait).await {
        Ok(view) => view,
        Err(_) => {
            panic!("Timed out waiting for {what} after {deadline:?} (see daemon events above)")
        }
    }
}

/// Wait for count probe results.
async fn wait_for_probes(
    events: &mut tokio::sync::broadcast::Receiver<Event>,
    count: usize,
    deadline: Duration,
) -> Vec<ProbeResult> {
    let wait = async {
        let mut results = Vec::new();
        while results.len() < count {
            match events.recv().await {
                Ok(Event::Probe { result }) => {
                    eprintln!("[e2e] Probe {result:?}");
                    results.push(result);
                }
                Ok(Event::State { view }) => {
                    eprintln!("[e2e] State during probe: stage={:?}", view.stage)
                }
                Ok(Event::Log { line }) => eprintln!("[e2e][{}] {}", line.target, line.message),
                Ok(Event::Notice { notice }) => {
                    eprintln!("[e2e] Notice {} {}", notice.code, notice.message)
                }
                Err(RecvError::Lagged(skipped)) => eprintln!("[e2e] Missed {skipped} events"),
                Err(RecvError::Closed) => panic!("Event channel closed"),
            }
        }
        results
    };
    match tokio::time::timeout(deadline, wait).await {
        Ok(results) => results,
        Err(_) => panic!("Timed out waiting for {count} probe results"),
    }
}

fn process_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

fn profile(name: &str, user: &str, port: u16) -> serde_json::Value {
    serde_json::json!({
        "remarks": name,
        "outbounds": [{
            "tag": "proxy", "protocol": "vless",
            "settings": {"vnext": [{
                "address": "127.0.0.1", "port": port,
                "users": [{"id": user, "encryption": "none"}]
            }]}
        }]
    })
}

fn balanced_profile(member_port: u16, fallback_port: u16, origin: SocketAddr) -> serde_json::Value {
    let mut fallback = profile("Backup", UUID_1, fallback_port)["outbounds"][0].take();
    fallback["tag"] = json!("backup");
    json!({
        "remarks": "Automatic", "outbounds": [
            {"protocol":"http", "tag":"pool-1", "settings":{"servers":[{"address":"127.0.0.1", "port":member_port}]}},
            fallback
        ],
        "routing": {
            "rules":[{"type":"field", "network":"tcp,udp", "balancerTag":"auto"}],
            "balancers":[{"tag":"auto","selector":["pool-"],"fallbackTag":"backup",
                "strategy":{"type":"leastLoad","settings":{"expected":1,"maxRTT":"150ms"}}}]
        },
        "observatory":{"subjectSelector":["pool-"],"probeURL":format!("http://{origin}/health"),"probeInterval":"100ms"}
    })
}

// This HTTP CONNECT member returns a distinct body. Delay only its health checks,
// so a slow member remains reachable and choosing it by mistake is observable.
async fn controlled_member() -> (u16, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let delay = Arc::new(AtomicUsize::new(0));
    let latency = delay.clone();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let delay = latency.load(Ordering::Relaxed);
            tokio::spawn(async move {
                let mut stream = BufReader::new(stream);
                let mut target = String::new();
                for connect in [true, false] {
                    let mut line = String::new();
                    while let Ok(n) = stream.read_line(&mut line).await {
                        if n == 0 {
                            return;
                        }
                        if line == "\r\n" {
                            break;
                        }
                        if line.starts_with("CONNECT ") {
                            target = line.split_ascii_whitespace().nth(1).unwrap().to_owned();
                        }
                        if line.starts_with("GET /health") || line.starts_with("HEAD /health") {
                            tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                        }
                        line.clear();
                    }
                    if connect {
                        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                    }
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nX-Target: {target}\r\nContent-Length: 4\r\nConnection: close\r\n\r\npool"
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (port, delay, task)
}

/// Control-plane daemon fixture. It never connects, so no Xray binary is required.
/// Keep curl subscription tests independent of the real-Xray datapath test so a missing engine
/// cannot mask a subscription regression.
struct ControlHarness {
    dir: PathBuf,
    client: tp_ipc::Client,
    shutdown_tx: tokio::sync::oneshot::Sender<()>,
    serve: tokio::task::JoinHandle<Result<(), ErrorBody>>,
}

impl ControlHarness {
    /// Write a supplied local_subscription as --subscription-file so the startup catalog contains
    /// "local". Refresh must reject an existing local record.
    async fn start(tag: &str, local_subscription: Option<&str>) -> ControlHarness {
        let dir = temp_dir(tag);
        if let Some(body) = local_subscription {
            std::fs::write(dir.join("subscription.txt"), body).unwrap();
        }
        Self::start_in(dir).await
    }

    async fn start_in(dir: PathBuf) -> ControlHarness {
        Self::start_with_core(
            dir.clone(),
            dir.join("xray-not-installed"),
            "http://127.0.0.1:1/generate_204".into(),
        )
        .await
    }

    async fn start_with_core(dir: PathBuf, xray_bin: PathBuf, probe_url: String) -> ControlHarness {
        let subscription_file = dir.join("subscription.txt");
        let socket_path = dir.join("daemon.sock");
        let daemon = Daemon::bootstrap(DaemonConfig {
            socket_path: socket_path.clone(),
            state_dir: dir.clone(),
            xray_bin,
            log_level: LogLevel::Info,
            subscription_file,
            probe_url,
        })
        .await
        .expect("bootstrap daemon");
        // bind() completes once the listener is ready.
        let bound = daemon.bind().await.expect("bind AF_UNIX socket");
        assert_eq!(bound.socket_path(), socket_path.as_path());
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let serve = tokio::spawn(async move { bound.serve(shutdown_rx).await });
        let client = tp_ipc::Client::connect(&socket_path, "subs-e2e")
            .await
            .expect("connect IPC client to daemon");
        ControlHarness {
            dir,
            client,
            shutdown_tx,
            serve,
        }
    }

    /// Signal shutdown, await serve within its deadline, and remove the temporary directory. Failed
    /// assertions leave artifacts for diagnosis.
    async fn shutdown(self) {
        let dir = self.stop().await;
        let _ = std::fs::remove_dir_all(dir);
    }

    // Reopen just the durable files, as in the other catalog restart tests.
    // Parallel tests can briefly retain the old directory lock after shutdown.
    async fn restart_dir(self) -> PathBuf {
        let old = self.stop().await;
        let saved = temp_dir("restart");
        for file in ["subscription.txt", "settings.json", "subscriptions.json"] {
            if old.join(file).try_exists().unwrap() {
                std::fs::copy(old.join(file), saved.join(file)).unwrap();
            }
        }
        std::fs::remove_dir_all(old).unwrap();
        saved
    }

    async fn stop(self) -> PathBuf {
        drop(self.client);
        self.shutdown_tx.send(()).expect("send shutdown signal");
        tokio::time::timeout(STOP_DEADLINE, self.serve)
            .await
            .expect("daemon must return after shutdown")
            .expect("join serve task")
            .expect("serve must exit normally");
        self.dir
    }
}

async fn list_nodes(client: &tp_ipc::Client) -> Vec<NodeView> {
    match client
        .request(Request::ListNodes { source: None })
        .await
        .expect("ListNodes")
    {
        Response::Nodes { nodes } => nodes,
        other => panic!("ListNodes expected Nodes, got {other:?}"),
    }
}

fn select_node(id: &NodeId) -> Request {
    Request::PatchSettings {
        patch: SettingsPatch {
            selected_node: Some(id.clone()),
            ..Default::default()
        },
    }
}

#[tokio::test]
async fn overlapping_probes_are_private_to_the_request_and_socket() {
    let harness = ControlHarness::start("overlap", None).await;
    let other = tp_ipc::Client::connect_with_topics(&harness.dir.join("daemon.sock"), "other", &[])
        .await
        .unwrap();
    let mut observer = harness.client.events();
    // Missing IDs return immediately without contacting a provider. Both sockets
    // start at the same request ID and all three requests share one portal.
    let check = async |client: &tp_ipc::Client, suffix: &str| {
        let node_ids = vec![NodeId::new("shared"), NodeId::new(suffix)];
        let mut replies = client
            .submit(Request::ProbeNodes {
                node_ids: node_ids.clone(),
            })
            .await
            .unwrap();
        for id in node_ids {
            let Response::Probe { sample } = replies.next_reply().await.unwrap() else {
                panic!("missing result")
            };
            assert_eq!(sample.node_id, id);
            assert_eq!(sample.error.unwrap().code, ErrorCode::NotFound);
        }
        assert_eq!(
            replies.next_reply().await.unwrap(),
            Response::Ok { warning: None }
        );
    };
    tokio::time::timeout(STOP_DEADLINE, async {
        tokio::join!(
            check(&harness.client, "one"),
            check(&other, r#"{"password":"synthetic"}"#),
            check(&harness.client, "three")
        );
    })
    .await
    .unwrap();
    // A later catalog change is a barrier on the broadcast stream.
    harness
        .client
        .request(Request::ImportNodes {
            payload: "trojan://fake@example.invalid:443#Barrier".into(),
        })
        .await
        .unwrap();
    tokio::time::timeout(STOP_DEADLINE, async {
        loop {
            match observer.recv().await.unwrap() {
                Event::Probe { .. } => panic!("unknown ID was broadcast"),
                Event::Log { line } if line.message.contains("Imported") => break,
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    other.close().await;
    harness.shutdown().await;
}

#[tokio::test]
async fn rejected_connection_requests_preserve_the_saved_portal() {
    let source = format!("vless://{UUID_1}@127.0.0.1:443?encryption=none#Test");
    let harness = ControlHarness::start("idle-switch", Some(&source)).await;
    let client = &harness.client;
    let node_id = list_nodes(client).await[0].id.clone();
    assert!(client.supports(Capability::ProxyMode));
    assert_eq!(
        client.supports(Capability::TunMode),
        cfg!(target_os = "macos")
    );
    if !cfg!(target_os = "macos") {
        let mode = RunMode::Tun;
        for request in [
            Request::Connect {
                node_id: node_id.clone(),
                mode,
            },
            Request::SwitchNode {
                node_id: node_id.clone(),
                mode,
            },
        ] {
            assert_eq!(
                client.request(request).await.unwrap_err().code,
                ErrorCode::Unsupported
            );
        }
    }
    // A stale switch must not start a proxy after disconnect.
    let switch = Request::SwitchNode {
        mode: RunMode::Proxy,
        node_id,
    };
    let error = client.request(switch).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
    assert!(error.message.contains("Not connected"));
    let Response::Settings(settings) = client.request(Request::GetSettings).await.unwrap() else {
        panic!("expected settings")
    };
    assert_eq!(settings.selected_node, None);
    harness.shutdown().await;
}

/// A picker write that failed on disk must not show up as a successful selection on the next read.
#[tokio::test]
async fn failed_destination_save_keeps_the_previous_selection() {
    let source = format!("vless://{UUID_1}@127.0.0.1:443?encryption=none#Test");
    let harness = ControlHarness::start("pick-save", Some(&source)).await;
    let nodes = list_nodes(&harness.client).await;
    let id = nodes[0].id.clone();
    std::fs::create_dir(harness.dir.join("settings.json")).unwrap(); // Reject atomic replacement.

    for request in [
        select_node(&id),
        Request::Connect {
            node_id: id,
            mode: RunMode::Proxy,
        },
    ] {
        assert_eq!(
            harness.client.request(request).await.unwrap_err().code,
            ErrorCode::Io
        );
        let Response::Settings(settings) =
            harness.client.request(Request::GetSettings).await.unwrap()
        else {
            panic!("expected settings")
        };
        assert_eq!(settings.selected_node, None);
    }
    harness.shutdown().await;
}

async fn add_subscription(client: &tp_ipc::Client, url: &str) -> SubscriptionId {
    match client
        .request(Request::AddSubscription { url: url.into() })
        .await
        .expect("AddSubscription response")
    {
        Response::SubscriptionAdded { id, .. } => id,
        other => panic!("AddSubscription expected SubscriptionAdded, got {other:?}"),
    }
}

/// Check the response variant here so the tests can focus on the list contents.
async fn list_subscriptions(client: &tp_ipc::Client) -> Vec<SubscriptionView> {
    match client
        .request(Request::ListSubscriptions { summary: false })
        .await
        .expect("ListSubscriptions response")
    {
        Response::Subscriptions { subscriptions } => subscriptions,
        other => panic!("ListSubscriptions expected Subscriptions, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn probe_measures_through_xray_with_logging_disabled() {
    let (origin, server) = start_origin().await;
    let port = free_port();
    let plan = tp_xray::probe::ProbePlan {
        xray_bin: which::which(xray_bin()).unwrap(),
        working_dir: temp_dir("probe-quiet"),
        config_json: serde_json::json!({
            "log": {"loglevel": "none"},
            "inbounds": [{"listen": "127.0.0.1", "port": port, "protocol": "socks"}],
            "outbounds": [{"protocol": "freedom"}]
        })
        .to_string(),
        targets: vec![tp_xray::probe::ProbeTarget {
            node_id: NodeId::new("local"),
            socks_addr: SocketAddr::from(([127, 0, 0, 1], port)),
        }],
    };
    let mut samples = Vec::new();
    tp_xray::probe::Prober::new(&format!("http://{origin}/"))
        .unwrap()
        .run(&plan, |sample| {
            samples.push(sample);
            async {}
        })
        .await
        .unwrap();
    assert_eq!(samples.len(), 1);
    assert!(samples[0].ttfb_ms.is_some(), "{samples:?}");
    server.abort();
    std::fs::remove_dir(plan.working_dir).unwrap();
}

/// Send more than a pipe buffer and put the invalid outbound at the end. Xray can report that
/// protocol only after it has received the whole config and EOF.
#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn probe_reports_xray_diagnostic_for_config_on_stdin() {
    let dir = temp_dir("probe-stdin");
    // The state directory can disappear after daemon startup. The probe must recreate it.
    std::fs::remove_dir(&dir).unwrap();
    let mut config_json = " ".repeat(1024 * 1024);
    config_json.push_str(r#"{"outbounds":[{"protocol":"unknown-probe-protocol"}]}"#);
    let plan = tp_xray::probe::ProbePlan {
        xray_bin: which::which(xray_bin()).expect("locate the test Xray executable"),
        working_dir: dir.clone(),
        config_json,
        targets: vec![tp_xray::probe::ProbeTarget {
            node_id: NodeId::new("local"),
            socks_addr: "127.0.0.1:0".parse().unwrap(),
        }],
    };
    let error = tp_xray::probe::Prober::new("http://127.0.0.1/")
        .unwrap()
        .run(&plan, |_| async {
            panic!("invalid core produced a result")
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::CoreExitedEarly);
    let detail = error.detail.as_ref().expect("Xray exit details");
    let lines = detail["recent_output"].as_array().expect("Xray output");
    assert!(
        lines.iter().any(|line| line
            .as_str()
            .unwrap_or("")
            .contains("unknown-probe-protocol")),
        "{detail}"
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    std::fs::remove_dir(dir).expect("a failed probe must leave the working directory empty");
}

fn test_certificate() -> serde_json::Value {
    let cert = std::process::Command::new(xray_bin())
        .args(["tls", "cert", "-domain=server.test", "-json"])
        .output()
        .unwrap();
    assert!(cert.status.success());
    serde_json::from_slice(&cert.stdout).unwrap()
}

async fn start_server(
    dir: &Path,
    config: serde_json::Value,
    tcp_ports: &[u16],
) -> tp_xray::RunningDatapath {
    let config_path = dir.join("server.json");
    std::fs::write(&config_path, config.to_string()).unwrap();
    let local = |port| SocketAddr::from(([127, 0, 0, 1], port));
    let mut server = tp_xray::start(&DatapathSpec {
        xray_bin: which::which(xray_bin()).expect("locate the test Xray server executable"),
        config_path,
        api_socket: config["api"]["listen"].as_str().map(Path::new),
        required_addrs: tcp_ports.iter().copied().map(local).collect(),
        log_level: LogLevel::Info,
        tun_fd: None,
    })
    .await
    .expect("start Xray server");
    server.wait_ready().await.expect("wait for Xray server");
    server
}

fn write_proxy_settings(dir: &Path) -> SocketAddr {
    let socks: SocketAddr = ([127, 0, 0, 1], free_port()).into();
    std::fs::write(
        dir.join("settings.json"),
        json!({"socks_listen":socks,"log_level":"info"}).to_string(),
    )
    .unwrap();
    socks
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn daemon_crash_releases_proxy_port() -> Result<(), Box<dyn std::error::Error>> {
    let dir = temp_dir("crash");
    let state = dir.join("state");
    std::fs::create_dir(&state)?;
    let socks = write_proxy_settings(&state);
    std::fs::write(
        state.join("subscription.txt"),
        profile("test", UUID_1, 1).to_string(),
    )?;
    let socket = dir.join("d.sock");
    let mut daemon = tokio::process::Command::new(env!("CARGO_BIN_EXE_tp-daemon"))
        .current_dir(&dir)
        .args(["--state-dir", "state", "--probe-url", "http://127.0.0.1:1/"])
        .arg("--socket")
        .arg(&socket)
        .arg("--xray")
        .arg(which::which(xray_bin())?)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(daemon.stdout.take().unwrap()).lines();
    tokio::time::timeout(CONNECT_DEADLINE, async {
        while let Some(line) = lines.next_line().await? {
            if line.starts_with("tp-daemon: listening") {
                break;
            }
        }
        let client = tp_ipc::Client::connect_with_topics(&socket, "crash-test", &[]).await?;
        let node_id = list_nodes(&client).await[0].id.clone();
        let request = Request::Connect {
            node_id: node_id.clone(),
            mode: RunMode::Proxy,
        };
        let mut replies = client.submit(request).await?;
        let Response::Status(view) = replies.next_reply().await? else {
            panic!("expected terminal status");
        };
        assert_eq!(view.stage, Stage::Connected);
        assert_eq!(view.mode, Some(RunMode::Proxy));
        assert_eq!(view.node_id, Some(node_id));
        drop(socks_session(socks).await);
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await??;
    daemon.kill().await?;
    tokio::time::timeout(STOP_DEADLINE, async {
        while std::net::TcpListener::bind(socks).is_err() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("proxy port still occupied after daemon exit");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

async fn start_proxy(dir: &Path, origin: SocketAddr) -> (ControlHarness, SocketAddr) {
    let socks = write_proxy_settings(dir);
    let harness = ControlHarness::start_with_core(
        dir.to_owned(),
        xray_bin(),
        format!("http://{origin}/generate_204"),
    )
    .await;
    (harness, socks)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Xray, run just test-xray"]
async fn real_xray_end_to_end() {
    let dir = temp_dir("run");

    // 1. Start the HTTP origin.
    let (origin_addr, origin_handle) = start_origin().await;
    eprintln!("[e2e] Origin http://{origin_addr} ({PAYLOAD_LEN} deterministic bytes)");

    let udp_origin = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let cert = test_certificate();
    let quic_port = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // 2. Start the loopback Xray server with VLESS and Hysteria 2 inbounds.
    let server_port = free_port();
    let server_addr = SocketAddr::from(([127, 0, 0, 1], server_port));
    let server_config = serde_json::json!({
        "log": { "loglevel": "warning" },
        "inbounds": [{
            "tag": "vless-in",
            "listen": "127.0.0.1",
            "port": server_port,
            "protocol": "vless",
            "settings": {
                "clients": [{ "id": UUID_1 }],
                "decryption": "none"
            },
            "streamSettings": { "network": "tcp" }
        }, {
            "listen": "127.0.0.1", "port": quic_port, "protocol": "hysteria",
            "settings": {"version": 2, "users": [{"auth": "test-auth"}]},
            "streamSettings": {
                "network": "hysteria", "security": "tls",
                "tlsSettings": {"certificates": [cert], "alpn": ["h3"]},
                "hysteriaSettings": {"version": 2}
            }
        }],
        "outbounds": [{
            "tag": "freedom-out",
            "protocol": "freedom",
            // Xray blocks loopback by default. Allow the HTTP origin for this test.
            "settings": { "finalRules": [
                { "action": "allow", "ip": ["127.0.0.1"], "port": origin_addr.port() },
                { "action": "allow", "ip": ["127.0.0.1"], "port": udp_origin.local_addr().unwrap().port() }
            ] }
        }]
    });
    let server = start_server(&dir, server_config, &[server_port]).await;
    eprintln!("[e2e] VLESS server ready at {server_addr}");

    // 3. Start the daemon with two nodes from the local subscription file.
    let hysteria = serde_json::json!({
        "remarks": "n2", "outbounds": [{
            "protocol": "hysteria", "tag": "proxy",
            "settings": {"version": 2, "address": "127.0.0.1", "port": quic_port},
            "streamSettings": {
                "network": "hysteria", "security": "tls",
                "hysteriaSettings": {"version": 2, "auth": "test-auth"},
                "tlsSettings": {
                    "serverName": "server.test", "alpn": ["h3"], "fingerprint": "firefox",
                    "disableSystemRoot": true,
                    "certificates": [{"usage":"verify", "certificate":cert["certificate"]}]
                },
                "finalmask": {"quicParams":{"congestion":"bbr", "debug":false}}
            }
        }]
    });
    let mut vless = profile("n1", UUID_1, server_port);
    vless["inbounds"] = json!([{"protocol":"socks",
        "sniffing":{"enabled":true,"destOverride":["http","tls"],"routeOnly":false}}]);
    let subscription = serde_json::json!([
        vless,
        {"outbounds":[{"protocol":"unsupported"}]},
        hysteria
    ])
    .to_string();
    let subscription_path = dir.join("subscription.txt");
    std::fs::write(&subscription_path, subscription).expect("write subscription body");

    let (harness, socks_addr) = start_proxy(&dir, origin_addr).await;
    let client = &harness.client;
    let hello = client.hello();
    eprintln!(
        "[e2e] daemon {} pid={} capabilities={:?}",
        hello.daemon_version, hello.pid, hello.capabilities
    );
    for expected in [
        Capability::Stats,
        Capability::Probe,
        Capability::ProbeCache,
        Capability::Subscriptions,
        Capability::NodeImport,
        Capability::SubscriptionFetch,
        Capability::ImportSubscriptionIfMissing,
        Capability::ImportLegacyPortal,
        Capability::ImportLinkIfMissing,
    ] {
        assert!(
            hello.capabilities.contains(&expected),
            "missing capability {expected:?}"
        );
    }

    let mut events = client.events();
    let nodes = list_nodes(client).await;
    assert_eq!(
        nodes.len(),
        2,
        "local subscription must contain two nodes: {nodes:?}"
    );
    let node1 = nodes
        .iter()
        .find(|n| n.name == "n1")
        .expect("n1")
        .id
        .clone();
    let node2 = nodes
        .iter()
        .find(|n| n.name == "n2")
        .expect("n2")
        .id
        .clone();
    eprintln!("[e2e] Nodes {node1} / {node2}");

    // 4.5. Import a node manually via ImportNodes.
    // Manual import is the offline alternative to SubscriptionFetch. Verify that a pasted link
    // appears in the catalog under Manual.
    let payload = "vless://11111111-2222-3333-4444-555555555555@imported.example.com:443?encryption=none&security=tls#ImportedNode";
    let response = client
        .request(Request::ImportNodes {
            payload: payload.to_string(),
        })
        .await
        .expect("ImportNodes response");
    let Response::NodesImported { ids, .. } = response else {
        panic!("import must return node IDs, got {response:?}");
    };
    assert_eq!(ids.len(), 1);
    let imported = list_nodes(client).await;
    assert!(
        imported.iter().any(|node| node.id == ids[0]
            && node.name == "ImportedNode"
            && node.source == Some(NodeSource::Manual)),
        "imported node must appear in the catalog under Manual: {imported:?}"
    );
    assert_eq!(
        imported.len(),
        3,
        "expected two local subscription nodes and one manual node: {imported:?}"
    );
    eprintln!("[e2e] Node count after manual import: {}", imported.len());

    // 5. Request a connection and wait for the Connected event.
    let response = client
        .request(Request::Connect {
            node_id: node1.clone(),
            mode: RunMode::Proxy,
        })
        .await
        .expect("Connect response");
    assert!(
        matches!(response, Response::Accepted),
        "Connect must return Accepted first: {response:?}"
    );
    let connected = wait_for_stage(&mut events, Stage::Connected, CONNECT_DEADLINE).await;
    let pid1 = connected
        .datapath
        .pid
        .expect("Connected must include a real PID");
    assert!(
        connected.datapath.ready_at_ms.is_some(),
        "Connected must include the readiness timestamp"
    );
    let version = connected.datapath.version.clone().unwrap_or_default();
    assert!(
        version.contains("Xray"),
        "version must come from actual Xray output: {version:?}"
    );
    eprintln!("[e2e] Connected pid={pid1} version={version}");

    // 6. Send a SOCKS5 request through the daemon's listener.
    let body = socks5_get(socks_addr, "127.0.0.1", origin_addr.port(), "/generate_204").await;
    assert_eq!(
        body.len(),
        PAYLOAD_LEN,
        "must receive every byte from the origin"
    );
    assert_eq!(body, expected_payload(), "body must match the origin");
    eprintln!("[e2e] SOCKS5 request received {} bytes", body.len());

    // HTTP clients share the same port with SOCKS.
    let stream = TcpStream::connect(socks_addr).await.unwrap();
    let body = http_get(
        stream,
        &origin_addr.to_string(),
        &format!("http://{origin_addr}/"),
    )
    .await;
    assert_eq!(body, expected_payload());

    // 7. Request a Status sample through StatsService.
    let status = match client.request(Request::Status).await.expect("Status") {
        Response::Status(view) => view,
        other => panic!("Status expected Status, got {other:?}"),
    };
    let stats = status.stats.expect("Status must include a measured sample");
    assert!(
        stats.downlink_bytes >= PAYLOAD_LEN as u64,
        "downlink must cover the {PAYLOAD_LEN} bytes transferred: {stats:?}"
    );
    assert!(
        stats.uplink_bytes > 0,
        "uplink must include the request bytes: {stats:?}"
    );
    assert!(
        stats.sampled_at_ms > 1_700_000_000_000,
        "sample timestamp must come from the clock"
    );
    eprintln!(
        "[e2e] stats uplink={} downlink={} sampled_at_ms={}",
        stats.uplink_bytes, stats.downlink_bytes, stats.sampled_at_ms
    );

    // 8. Switch nodes, check for a new process, and repeat the request.
    // A VPN-only switch must not change an active proxy or its saved selection.
    let rejected = client
        .request(Request::SwitchNode {
            node_id: node2.clone(),
            mode: RunMode::Tun,
        })
        .await
        .unwrap_err();
    assert_eq!(
        rejected.code,
        if cfg!(target_os = "macos") {
            ErrorCode::Conflict
        } else {
            ErrorCode::Unsupported
        }
    );
    assert!(
        matches!(client.request(Request::GetSettings).await.unwrap(),
        Response::Settings(settings) if settings.selected_node.as_ref() == Some(&node1))
    );
    assert!(matches!(client.request(Request::Status).await.unwrap(),
        Response::Status(view) if view.datapath.pid == Some(pid1) && view.node_id.as_ref() == Some(&node1)));
    let response = client
        .request(Request::SwitchNode {
            mode: RunMode::Proxy,
            node_id: node2.clone(),
        })
        .await
        .expect("SwitchNode response");
    assert!(
        matches!(response, Response::Accepted),
        "SwitchNode must return Accepted first: {response:?}"
    );
    let switched = wait_for_state(
        &mut events,
        "Connected on the new PID after switch",
        move |view| view.stage == Stage::Connected && view.datapath.pid != Some(pid1),
        CONNECT_DEADLINE,
    )
    .await;
    let pid2 = switched
        .datapath
        .pid
        .expect("switched session must have a new PID");
    assert_ne!(pid1, pid2, "switching nodes must replace the core process");
    assert!(
        !process_alive(pid1),
        "old core must exit after switching nodes"
    );
    let body2 = socks5_get(socks_addr, "127.0.0.1", origin_addr.port(), "/generate_204").await;
    assert_eq!(
        body2,
        expected_payload(),
        "new node must return the entire payload"
    );
    eprintln!(
        "[e2e] After switch pid={pid2}, received {} bytes again",
        body2.len()
    );

    tokio::time::timeout(CONNECT_DEADLINE, udp_round_trip(socks_addr, &udp_origin))
        .await
        .expect("UDP through Hysteria 2");

    // Sample the second node's real counters. They must be positive.
    let status = match client.request(Request::Status).await.expect("Status(2)") {
        Response::Status(view) => view,
        other => panic!("Status expected Status, got {other:?}"),
    };
    let stats2 = status
        .stats
        .expect("statistics must be available after switching");
    assert!(stats2.downlink_bytes >= PAYLOAD_LEN as u64, "{stats2:?}");
    eprintln!("[e2e] Post-switch stats downlink={}", stats2.downlink_bytes);

    // 9. TailLogs must include the core's own output.
    let logs = match client
        .request(Request::TailLogs { lines: 200 })
        .await
        .expect("TailLogs")
    {
        Response::Logs { logs } => logs,
        other => panic!("TailLogs expected Logs, got {other:?}"),
    };
    assert!(
        logs.iter().any(|line| line.target.starts_with("xray.")),
        "TailLogs must contain actual core output ({} lines returned)",
        logs.len()
    );
    let destination = origin_addr.to_string();
    assert!(
        !logs.iter().any(|line| line.message.contains(&destination)),
        "Default proxy logs must omit traffic destinations"
    );
    eprintln!(
        "[e2e] TailLogs returned {} lines including core output",
        logs.len()
    );

    // 10. Disconnect, wait for Disconnected and confirm the process exited.
    let response = client
        .request(Request::Disconnect)
        .await
        .expect("Disconnect response");
    assert!(matches!(response, Response::Accepted));
    let disconnected = wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
    assert!(
        disconnected.last_error.is_none(),
        "normal disconnect must clear last_error: {:?}",
        disconnected.last_error
    );
    assert!(
        !process_alive(pid2),
        "core process must exit on disconnect (pid={pid2})"
    );
    assert!(TcpStream::connect(socks_addr).await.is_err());
    eprintln!("[e2e] Disconnected. PID {pid2} has exited.");

    // 11. Probe actual TTFB through an auxiliary core with one SOCKS port per node.
    // Reserve the old config path so writing probe.json would fail even if the probe later deleted it.
    std::fs::create_dir(dir.join("probe.json")).expect("reserve the old probe config path");
    let response = client
        .request(Request::ProbeNodes {
            node_ids: vec![node1.clone(), node2.clone()],
        })
        .await
        .expect("ProbeNodes response");
    assert!(matches!(response, Response::Accepted));
    let results = wait_for_probes(&mut events, 2, PROBE_DEADLINE).await;
    for result in &results {
        assert!(
            result.is_consistent(),
            "expected exactly one measured value or failure: {result:?}"
        );
        assert!(
            result.ttfb_ms.is_some(),
            "expected a measured TTFB through the node: {result:?}"
        );
    }
    for result in &results {
        eprintln!(
            "[e2e] TTFB {} = {}ms",
            result.node_id,
            result.ttfb_ms.unwrap_or(0)
        );
    }

    let Response::Probes { results: cached } = client
        .request(Request::CachedProbes {
            node_ids: vec![node1.clone(), node2.clone()],
        })
        .await
        .unwrap()
    else {
        panic!("expected cached results")
    };
    assert_eq!(cached.len(), 2);
    assert!(results.iter().all(|result| cached.contains(result)));

    // Change one field at a time against the same working server and trust root.
    let mut wrong_auth = hysteria.clone();
    wrong_auth["remarks"] = "Bad auth".into();
    wrong_auth["outbounds"][0]["streamSettings"]["hysteriaSettings"]["auth"] = "incorrect".into();
    let mut wrong_name = hysteria;
    wrong_name["remarks"] = "Bad certificate".into();
    wrong_name["outbounds"][0]["streamSettings"]["tlsSettings"]["serverName"] = "wrong.test".into();
    let Response::NodesImported { ids, .. } = client
        .request(Request::ImportNodes {
            payload: serde_json::json!([wrong_auth, wrong_name]).to_string(),
        })
        .await
        .unwrap()
    else {
        panic!("expected imported nodes")
    };
    assert_eq!(ids.len(), 2);
    // A working control in the same process rules out a failed probe-core launch.
    client
        .request(Request::ProbeNodes {
            node_ids: vec![node2.clone(), ids[0].clone(), ids[1].clone()],
        })
        .await
        .unwrap();
    let results = wait_for_probes(&mut events, 3, PROBE_DEADLINE).await;
    assert!(results
        .iter()
        .any(|r| r.node_id == node2 && r.ttfb_ms.is_some()));
    for id in ids {
        let result = results.iter().find(|r| r.node_id == id).unwrap();
        assert_eq!(result.error.as_ref().unwrap().code, ErrorCode::Io);
    }

    // Exercise Xray's actual health selection and fallback on new connections in one session.
    let (port, delay, member) = controlled_member().await;
    let group = balanced_profile(port, server_port, origin_addr);
    let Response::NodesImported { ids, .. } = client
        .request(Request::ImportNodes {
            payload: json!([group]).to_string(),
        })
        .await
        .unwrap()
    else {
        panic!("expected group")
    };
    assert_eq!(ids.len(), 1);
    client
        .request(Request::Connect {
            node_id: ids[0].clone(),
            mode: RunMode::Proxy,
        })
        .await
        .unwrap();
    wait_for_stage(&mut events, Stage::Connected, CONNECT_DEADLINE).await;
    for (latency, expected) in [
        (0, b"pool".to_vec()),
        (350, expected_payload()),
        (0, b"pool".to_vec()),
    ] {
        delay.store(latency, Ordering::Relaxed);
        tokio::time::timeout(CONNECT_DEADLINE, async {
            let mut interval = tokio::time::interval(Duration::from_millis(100));
            loop {
                interval.tick().await;
                if socks5_get(socks_addr, "127.0.0.1", origin_addr.port(), "/data").await
                    == expected
                {
                    break;
                }
            }
        })
        .await
        .expect("Xray did not switch to the expected member");
        if latency != 0 {
            tokio::time::timeout(CONNECT_DEADLINE, udp_round_trip(socks_addr, &udp_origin))
                .await
                .expect("UDP fallback");
        }
    }
    client.request(Request::Disconnect).await.unwrap();
    wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
    // The listener can become ready before the first burst observation. A dead
    // fallback must not poison the cache while a healthy member is warming up.
    delay.store(300, Ordering::Relaxed);
    let mut cold = balanced_profile(port, free_port(), origin_addr);
    cold.as_object_mut().unwrap().remove("observatory");
    cold["remarks"] = json!("Cold start");
    cold["routing"]["balancers"][0]["strategy"]["settings"]["maxRTT"] = json!("2s");
    cold["burstObservatory"] = json!({"subjectSelector":["pool-"],"pingConfig":{
        "destination":format!("http://{origin_addr}/health"), "timeout":"2s","sampling":1
    }});
    let Response::NodesImported { ids: cold_ids, .. } = client
        .request(Request::ImportNodes {
            payload: cold.to_string(),
        })
        .await
        .unwrap()
    else {
        panic!("expected group")
    };
    client
        .request(Request::ProbeNodes { node_ids: cold_ids })
        .await
        .unwrap();
    let results = wait_for_probes(&mut events, 1, PROBE_DEADLINE).await;
    assert!(results[0].ttfb_ms.is_some(), "{results:?}");
    member.abort();
    // With the member offline, the separate probe process should still reach the fallback.
    client
        .request(Request::ProbeNodes {
            node_ids: vec![ids[0].clone(), node1.clone()],
        })
        .await
        .unwrap();
    let results = wait_for_probes(&mut events, 2, PROBE_DEADLINE).await;
    assert!(results.iter().all(|r| r.ttfb_ms.is_some()), "{results:?}");

    // 12. Run three connect/disconnect cycles with a measured sample in each.
    // Regression test for independent API and SOCKS listener readiness. Waiting only for SOCKS
    // allowed a refused stats connection to leave an entire session without measurements.
    // Exercise quiet startup separately from the earlier log forwarding assertion.
    let reply = client
        .request(Request::PatchSettings {
            patch: SettingsPatch {
                log_level: Some(LogLevel::Error),
                ..Default::default()
            },
        })
        .await
        .expect("set error-only logging");
    assert_eq!(reply, Response::Ok { warning: None });
    let mut previous_pid = pid2;
    for round in 1..=3u32 {
        let node = if round % 2 == 1 {
            node1.clone()
        } else {
            node2.clone()
        };
        let response = client
            .request(Request::Connect {
                node_id: node,
                mode: RunMode::Proxy,
            })
            .await
            .expect("Connect response for this cycle");
        assert!(matches!(response, Response::Accepted));
        let prev = previous_pid;
        let connected = wait_for_state(
            &mut events,
            "Connected on a new PID for this cycle",
            move |view| view.stage == Stage::Connected && view.datapath.pid != Some(prev),
            CONNECT_DEADLINE,
        )
        .await;
        let pid = connected
            .datapath
            .pid
            .expect("Connected must include the PID");

        let body = socks5_get(socks_addr, "127.0.0.1", origin_addr.port(), "/generate_204").await;
        assert_eq!(
            body.len(),
            PAYLOAD_LEN,
            "cycle {round} must return the entire payload"
        );

        let status = match client
            .request(Request::Status)
            .await
            .expect("Status for this cycle")
        {
            Response::Status(view) => view,
            other => panic!("Status expected Status, got {other:?}"),
        };
        let stats = match status.stats {
            Some(stats) => stats,
            None => panic!(
                "cycle {round} must return measured stats (API listener readiness regression)"
            ),
        };
        assert!(
            stats.downlink_bytes >= PAYLOAD_LEN as u64,
            "cycle {round} downlink must be at least {PAYLOAD_LEN}: {stats:?}"
        );
        assert!(stats.sampled_at_ms > 1_700_000_000_000);
        eprintln!(
            "[e2e] Cycle {round} pid={pid} uplink={} downlink={}",
            stats.uplink_bytes, stats.downlink_bytes
        );

        let response = client
            .request(Request::Disconnect)
            .await
            .expect("Disconnect response for this cycle");
        assert!(matches!(response, Response::Accepted));
        wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
        assert!(
            !process_alive(pid),
            "cycle {round} must release pid={pid} on disconnect"
        );
        previous_pid = pid;
    }

    // TUN acceptance is exercised in session/tests.rs with an isolated helper.
    // Even a promptly cancelled TUN request here could reach the installed helper.
    // 13. Shut down.
    server.stop().await.expect("stop Xray server");
    harness.shutdown().await;
    origin_handle.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Xray, run just test-xray"]
async fn advanced_vless_subscription() {
    let (origin, http) = start_origin().await;
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp_addr = udp.local_addr().unwrap();
    let ws = free_port();
    let xhttp = free_port();
    let target = free_port();
    let cert = test_certificate();
    let inbound = |port: u16, stream: serde_json::Value| {
        json!({
            "listen":"127.0.0.1", "port":port, "protocol":"vless",
            "settings":{"clients":[{"id":UUID_1}], "decryption":"none"},
            "streamSettings":stream
        })
    };
    // Use a local TLS target for REALITY and a disposable key pair.
    let config = json!({
        "inbounds":[
            inbound(target, json!({"network":"tcp","security":"tls",
                "tlsSettings":{"certificates":[cert],"alpn":["h2"]}})),
            inbound(ws, json!({"network":"ws","wsSettings":{"path":"/ws","host":"cdn.test"},
                "security":"tls","tlsSettings":{"certificates":[cert],"alpn":["http/1.1"]}})),
            inbound(xhttp, json!({"network":"xhttp",
                "xhttpSettings":{"mode":"stream-one","path":"/upload","host":"cdn.test",
                    "extra":{"xPaddingBytes":"50-150"}},
                "security":"reality","realitySettings":{"target":format!("127.0.0.1:{target}"),
                    "serverNames":["server.test"],"shortIds":["abcd"],
                    "privateKey":"aEOW_fFN3IQa5ncI_KvGEA2H3vHD2g5hlzb9tNsColE"}}))
        ],
        // Redirect only on the server so the client sees UDP/443 without a privileged bind.
        "routing":{"rules":[{"type":"field","network":"udp","port":443,"outboundTag":"udp443"}]},
        "outbounds":[
            {"protocol":"freedom","settings":{"finalRules":[
                {"action":"allow","ip":["127.0.0.1"],"port":origin.port()},
                {"action":"allow","ip":["127.0.0.1"],"port":udp_addr.port()}]}},
            {"protocol":"freedom","tag":"udp443","settings":{"redirect":udp_addr.to_string(),
                "finalRules":[{"action":"allow","ip":["127.0.0.1"]}]}}
        ]
    });
    let dir = temp_dir("vless");
    let server = start_server(&dir, config, &[ws, xhttp, target]).await;

    let extra = json!({"xPaddingBytes":"50-150","xmux":{"maxConcurrency":"4-8","maxConnections":0,
        "cMaxReuseTimes":0,"hKeepAlivePeriod":0,"hMaxReusableSecs":"60-120"}});
    let fm = json!({"tcp":[{"type":"fragment","settings":{"packets":"tlshello","length":"10-20","delay":0}}]});
    let links = format!("vless://{UUID_1}@127.0.0.1:{xhttp}?type=xhttp&mode=stream-one&host=cdn.test&path=/upload&security=reality&sni=server.test&fp=chrome&sid=abcd&pbk=Uw4mTN7wER_VmM82incilBTPZWpIAlswL3L2DPtle00&extra={extra}#XHTTP\n\
        vless://{UUID_1}@127.0.0.1:{ws}?type=ws&host=cdn.test&path=/ws&security=tls&sni=front.test&fp=chrome&alpn=http%2F1.1&vcn=server.test&fm={fm}#WS");
    let nodes = tp_subs::parse_links(&links).unwrap();
    let mut ws_out = nodes[1].outbound.clone();
    assert!(ws_out.get("mux").is_none());
    ws_out["mux"] =
        json!({"enabled":true,"concurrency":8,"xudpConcurrency":16,"xudpProxyUDP443":"reject"});
    let mut xhttp_out = nodes[0].outbound.clone();
    xhttp_out["mux"] = json!({"enabled":false});
    // Trust the synthetic root only in this subscription. A leaf pin would bypass name checks.
    let tls = &mut ws_out["streamSettings"]["tlsSettings"];
    tls["disableSystemRoot"] = json!(true);
    tls["certificates"] = json!([{"usage":"verify","certificate":cert["certificate"]}]);
    let mut mismatch = ws_out.clone();
    mismatch["streamSettings"]["tlsSettings"]["verifyPeerCertByName"] = json!("wrong.test");
    let mut allow = ws_out.clone();
    allow["mux"]["xudpProxyUDP443"] = json!("allow");
    let profiles = json!([
        {"remarks":"WS","outbounds":[ws_out]},
        {"remarks":"XHTTP","outbounds":[xhttp_out]},
        {"remarks":"Allow","outbounds":[allow]},
        {"remarks":"Mismatch","outbounds":[mismatch]}
    ]);
    let refreshed = profiles.to_string();
    let (feed, _) = subscription_responses(move |index| {
        let body = if index == 0 {
            links.clone()
        } else {
            refreshed.clone()
        };
        format!("200 OK\r\n\r\n{body}")
    });
    let initial = ControlHarness::start("vless-add", None).await;
    let id = add_subscription(&initial.client, &format!("http://{feed}/sub")).await;
    let records: serde_json::Value =
        serde_json::from_slice(&std::fs::read(initial.dir.join("subscriptions.json")).unwrap())
            .unwrap();
    assert_eq!(records[0]["nodes"], json!(nodes));
    initial
        .client
        .request(Request::RefreshSubscription { id })
        .await
        .unwrap();
    std::fs::copy(
        initial.dir.join("subscriptions.json"),
        dir.join("subscriptions.json"),
    )
    .unwrap();
    initial.shutdown().await;

    let (harness, socks) = start_proxy(&dir, origin).await;
    let client = &harness.client;
    let mut events = client.events();
    let saved = list_nodes(client).await;
    assert_eq!(saved.len(), 4);
    assert_eq!(saved[0].id, nodes[1].id);
    assert_eq!(saved[1].id, nodes[0].id);
    client
        .request(Request::ProbeNodes {
            node_ids: saved.iter().map(|n| n.id.clone()).collect(),
        })
        .await
        .unwrap();
    let results = wait_for_probes(&mut events, 4, PROBE_DEADLINE).await;
    for node in &saved {
        let result = results.iter().find(|r| r.node_id == node.id).unwrap();
        assert_eq!(
            result.ttfb_ms.is_some(),
            node.name != "Mismatch",
            "{result:?}"
        );
    }

    for (index, node) in saved[..3].iter().enumerate() {
        client
            .request(Request::Connect {
                node_id: node.id.clone(),
                mode: RunMode::Proxy,
            })
            .await
            .unwrap();
        wait_for_stage(&mut events, Stage::Connected, CONNECT_DEADLINE).await;
        let active: serde_json::Value =
            serde_json::from_slice(&std::fs::read(harness.dir.join("xray.json")).unwrap()).unwrap();
        let mut expected = profiles[index]["outbounds"][0].clone();
        expected["tag"] = json!(tp_xrayconf::node_tag(&node.id));
        assert_eq!(active["outbounds"][0], expected);
        assert_eq!(
            active["routing"]["rules"][0]["outboundTag"],
            expected["tag"]
        );
        let body = tokio::time::timeout(
            CONNECT_DEADLINE,
            socks5_get(socks, "127.0.0.1", origin.port(), "/data"),
        )
        .await
        .unwrap();
        assert_eq!(body, expected_payload());
        if node.name == "WS" {
            tokio::time::timeout(CONNECT_DEADLINE, udp_round_trip(socks, &udp))
                .await
                .unwrap();
            let (_control, _client) = send_udp(socks, 443).await;
            assert!(
                tokio::time::timeout(Duration::from_secs(1), udp.recv(&mut [0; 128]))
                    .await
                    .is_err()
            );
        } else if node.name == "Allow" {
            tokio::time::timeout(CONNECT_DEADLINE, udp_round_trip_to(socks, &udp, 443))
                .await
                .unwrap();
        }
        client.request(Request::Disconnect).await.unwrap();
        wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
    }
    server.stop().await.unwrap();
    harness.shutdown().await;
    http.abort();
}

/// Exercise AddSubscription, ListSubscriptions and RefreshSubscription.
/// Adding must record the node count and fetch time. Refreshing must issue a second HTTP request.
/// The "local" subscription is reloaded from a file on startup and cannot be refreshed over HTTP.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_subscription_add_list_and_refresh() {
    // Seed a real local subscription with one node. Refusing its refresh must not depend on a
    // missing record.
    let local =
        format!("vless://{UUID_1}@127.0.0.1:443?encryption=none&security=none#local-node\n");
    let harness = ControlHarness::start("subs", Some(&local)).await;

    // Initially, only the "local" file subscription exists.
    let before = list_subscriptions(&harness.client).await;
    assert_eq!(
        before.len(),
        1,
        "expected only the local file subscription on startup: {before:?}"
    );
    assert_eq!(before[0].id.as_str(), "local", "{before:?}");

    // Serve a subscription body with two VLESS nodes over local HTTP.
    let body = format!(
        "vless://{UUID_1}@127.0.0.1:443?encryption=none&security=none#remote-1\n\
         vless://{UUID_2}@127.0.0.1:8443?encryption=none&security=none#remote-2\n"
    );
    let (origin, hits) = start_subscription_server(body);
    let url = format!("http://{origin}/sub");

    // ---- 1. AddSubscription -------------------------------------------------
    let id = add_subscription(&harness.client, &url).await;
    // A cache hit or old file would not increment the origin's counter.
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "adding the subscription must send one HTTP request"
    );

    let views = list_subscriptions(&harness.client).await;
    assert_eq!(
        views.len(),
        2,
        "expected local and remote subscriptions: {views:?}"
    );
    let remote = views
        .iter()
        .find(|view| view.id == id)
        .expect("the added subscription must appear in the list");
    assert_eq!(
        remote.url, url,
        "list must return the URL supplied by the user"
    );
    assert_eq!(
        remote.node_count, 2,
        "expected two VLESS links in the response: {remote:?}"
    );
    let fetched_at_ms = remote
        .fetched_at_ms
        .expect("successful fetch must include a timestamp");
    assert!(
        fetched_at_ms > 1_700_000_000_000,
        "fetched_at_ms must be a real timestamp: {fetched_at_ms}"
    );

    // Fetched nodes must enter the catalog under their subscription for grouping in the UI.
    let nodes = list_nodes(&harness.client).await;
    let source = NodeSource::Subscription { id: id.clone() };
    for name in ["remote-1", "remote-2"] {
        assert!(
            nodes
                .iter()
                .any(|node| node.name == name && node.source.as_ref() == Some(&source)),
            "remote node {name} must appear under {id}: {nodes:?}"
        );
    }
    assert!(
        nodes.iter().any(|node| node.name == "local-node"),
        "remote download must preserve local subscription nodes: {nodes:?}"
    );
    assert_eq!(
        nodes.len(),
        3,
        "expected one local and two remote nodes: {nodes:?}"
    );

    // 2. Refresh and check for a second HTTP request.
    let response = harness
        .client
        .request(Request::RefreshSubscription { id: id.clone() })
        .await
        .expect("RefreshSubscription response");
    assert_eq!(response, Response::Ok { warning: None });
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "refresh must make another HTTP request"
    );
    let views = list_subscriptions(&harness.client).await;
    let remote = views
        .iter()
        .find(|view| view.id == id)
        .expect("refresh must preserve the subscription ID");
    assert_eq!(
        remote.node_count, 2,
        "refresh should still return two nodes: {remote:?}"
    );
    assert!(
        remote.fetched_at_ms.is_some(),
        "successful refresh must update fetched_at_ms: {remote:?}"
    );

    // 3. File-backed subscriptions cannot be refreshed remotely.
    let error = harness
        .client
        .request(Request::RefreshSubscription {
            id: SubscriptionId::new("local"),
        })
        .await
        .expect_err("refreshing a local file subscription must fail");
    assert_eq!(error.code, ErrorCode::InvalidRequest, "{error:?}");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        2,
        "rejected refresh must not issue an HTTP request"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn refresh_keeps_a_missing_selection_without_choosing_another_node() {
    let (origin, _) = subscription_responses(|index| {
        let host = if index == 0 { "old" } else { "new" };
        format!("200 OK\r\n\r\ntrojan://fake@{host}.example:443#Portal")
    });
    let harness = ControlHarness::start("missing-selection", None).await;
    let client = &harness.client;
    let id = add_subscription(client, &format!("http://{origin}/sub")).await;
    let selected = list_nodes(client).await[0].id.clone();
    client.request(select_node(&selected)).await.unwrap();

    client
        .request(Request::RefreshSubscription { id })
        .await
        .unwrap();
    let nodes = list_nodes(client).await;
    assert_eq!(nodes.len(), 1);
    assert_ne!(nodes[0].id, selected);
    let error = client.request(select_node(&selected)).await.unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
    let Response::Settings(settings) = client.request(Request::GetSettings).await.unwrap() else {
        panic!("expected settings")
    };
    assert_eq!(settings.selected_node, Some(selected));
    let saved = tp_settings::load(&harness.dir.join("settings.json")).unwrap();
    assert_eq!(saved.selected_node, settings.selected_node);
    harness.shutdown().await;
}

#[tokio::test]
async fn partial_import_reports_skipped_profiles_on_the_request() {
    let harness = ControlHarness::start("partial-import", None).await;
    let payload = json!([profile("First", UUID_1, 443), null]).to_string();
    let reply = harness
        .client
        .request(Request::ImportNodes { payload })
        .await
        .unwrap();
    assert!(
        matches!(reply, Response::NodesImported {ids, warning: Some(warning)}
        if ids.len() == 1 && warning.contains("[2]"))
    );
    harness.shutdown().await;
}

#[tokio::test]
async fn mixed_profiles_survive_reordering_failed_refresh_and_restart() {
    let (origin, _) = subscription_responses(|index| {
        let first = profile("First", UUID_1, 443);
        let mut second = balanced_profile(8443, 443, "127.0.0.1:80".parse().unwrap());
        second["outbounds"][1]["settings"]["vnext"][0]["address"] = json!("localhost");
        second["dns"] = json!({"servers": if index==0 {
            ["https://one.test/a","https://two.test/b"]
        } else {
            ["https://two.test/b","https://one.test/a"]
        },"queryStrategy":"UseIP"});
        let unsupported = serde_json::json!({"outbounds":[{"protocol":"secret"}]});
        let body = match index {
            0 => serde_json::json!([first, unsupported, second]),
            1 => serde_json::json!([second, first, unsupported]),
            2 => {
                second["outbounds"][1]["targetStrategy"] = json!("ForceIP");
                json!([second])
            }
            3 => {
                second["outbounds"][1]["streamSettings"] =
                    json!({"sockopt":{"addressPortStrategy":"SrvPortOnly"}});
                json!([second])
            }
            _ => serde_json::json!([unsupported]),
        };
        format!("200 OK\r\n\r\n{body}")
    });
    let harness = ControlHarness::start("arrays", None).await;
    let saved_dns = |dir: &Path| {
        let data = std::fs::read(dir.join("subscriptions.json")).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&data).unwrap();
        let nodes = saved[0]["nodes"].as_array().unwrap();
        nodes
            .iter()
            .find(|node| node["name"] == "Automatic")
            .unwrap()["dns"]
            .clone()
    };
    let client = &harness.client;
    let Response::SubscriptionAdded {
        id,
        warning: Some(warning),
    } = client
        .request(Request::AddSubscription {
            url: format!("http://{origin}/sub"),
        })
        .await
        .unwrap()
    else {
        panic!("missing skipped-profile warning")
    };
    assert!(warning.contains("[2]") && !warning.contains("secret"));
    assert_eq!(
        saved_dns(&harness.dir),
        json!({"servers":["https://one.test/a","https://two.test/b"],"queryStrategy":"UseIP"})
    );
    let nodes = list_nodes(client).await;
    assert_eq!(nodes.len(), 2);
    let selected = nodes
        .iter()
        .find(|n| n.name == "Automatic")
        .unwrap()
        .id
        .clone();
    client.request(select_node(&selected)).await.unwrap();
    let refresh = || Request::RefreshSubscription { id: id.clone() };
    let Response::Ok {
        warning: Some(warning),
    } = client.request(refresh()).await.unwrap()
    else {
        panic!("missing skipped-profile warning")
    };
    assert!(warning.contains("[3]") && !warning.contains("secret"));
    let refreshed = list_nodes(client).await;
    assert_eq!(refreshed.len(), 2);
    assert_eq!(refreshed[0].name, "Automatic");
    assert_eq!(refreshed[0].id, selected);
    let view = &list_subscriptions(client).await[0];
    assert_eq!(view.node_count, 2);
    let Response::Logs { logs } = client
        .request(Request::TailLogs { lines: 20 })
        .await
        .unwrap()
    else {
        panic!("expected logs")
    };
    for pos in ["[2]", "[3]"] {
        assert!(logs
            .iter()
            .any(|l| l.level == LogLevel::Warn && l.message.contains(pos)));
    }
    assert!(!format!("{logs:?}").contains("secret"));
    let path = harness.dir.join("subscriptions.json");
    let saved = std::fs::read(&path).unwrap();
    // Reject recursive DNS, an unpinnable fallback and an unsupported protocol.
    for _ in 0..3 {
        let error = client.request(refresh()).await.unwrap_err();
        assert!(!format!("{error:?}").contains("secret"));
        assert_eq!(list_nodes(client).await, refreshed);
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
    let expected_dns =
        json!({"servers":["https://two.test/b","https://one.test/a"],"queryStrategy":"UseIP"});
    assert_eq!(saved_dns(&harness.dir), expected_dns);
    let saved = temp_dir("saved-arrays");
    for file in ["subscriptions.json", "settings.json"] {
        std::fs::copy(harness.dir.join(file), saved.join(file)).unwrap();
    }
    harness.shutdown().await;
    let restarted = ControlHarness::start_in(saved).await;
    assert_eq!(list_nodes(&restarted.client).await, refreshed);
    assert_eq!(saved_dns(&restarted.dir), expected_dns);
    let Response::Settings(settings) = restarted
        .client
        .request(Request::GetSettings)
        .await
        .unwrap()
    else {
        panic!("expected settings")
    };
    assert_eq!(settings.selected_node, Some(selected));
    restarted.shutdown().await;
}

#[tokio::test]
async fn provider_metadata_follows_the_last_successful_subscription() {
    const LINK: &str = "trojan://fake@node.example:443#Portal";
    let initial = SubscriptionUsage {
        used_bytes: Some(12_000_000_000),
        total_bytes: Some(100_000_000_000),
        expires_at_ms: Some(1_800_000_000_000),
    };
    let refreshed = SubscriptionUsage {
        used_bytes: Some(14_000_000_000),
        total_bytes: Some(0),
        expires_at_ms: None,
    };
    const CAPPED: &str = "Subscription-Userinfo: upload=2000000000; download=10000000000; total=100000000000; expire=1800000000";
    const UNLIMITED: &str =
        "subscription-userinfo: download=13000000000; upload=1000000000; total=0; expire=0";
    const INVALID: &str = "subscription-userinfo: total=bad; expire=oops";
    const SUPPORT: &str = "https://help.example.invalid/ticket?token=private";
    const ACCOUNT: &str = "https://example.invalid/account/a";
    const NEW_ACCOUNT: &str = "https://example.invalid/account/b";
    let (origin, _) = subscription_responses(|index| match index {
        0 => "302 Found\r\nLocation: /feed\r\nannounce: Ignore redirect\r\n\
              profile-title: Ignore\r\nsupport-url: https://redirect.invalid/\r\n\r\n"
            .into(),
        1 => format!(
            "200 OK\r\nAnnounce: Tonight\r\n{CAPPED}\r\nProfile-Title: North\r\n\
             profile-update-interval: 12\r\nSupport-URL: {SUPPORT}\r\n\
             Profile-Web-Page-URL: {ACCOUNT}\r\n\r\n#announce: Fallback\n{LINK}"
        ),
        2 => format!(
            "200 OK\r\nannounce: Base64:VG9tb3Jyb3c=\r\n{UNLIMITED}\r\n\
             profile-title: base64:U291dGg=\r\nsupport-url: file:///tmp/help\r\n\
             profile-web-page-url: {NEW_ACCOUNT}\r\n\r\n{LINK}"
        ),
        3 => "503 Unavailable\r\nannounce: Not saved\r\n\r\n".into(),
        4 => format!("200 OK\r\nsupport-url: {SUPPORT}\r\n\r\ninvalid feed"),
        5 => format!(
            "200 OK\r\nannounce: BASE64:!!!\r\n{INVALID}\r\nprofile-title: base64:!\r\n\
             profile-web-page-url: https://\r\n\r\n{LINK}"
        ),
        6 => format!(
            "200 OK\r\n{CAPPED}\r\nprofile-title: North\r\nsupport-url: {SUPPORT}\r\n\r\n\
             #announce: In feed\n{LINK}"
        ),
        _ => format!("200 OK\r\n\r\n{LINK}"),
    });
    let harness = ControlHarness::start("metadata", None).await;
    let id = add_subscription(&harness.client, &format!("http://{origin}/sub")).await;
    let path = harness.dir.join("subscriptions.json");
    let imported = (
        Some("Tonight"),
        Some(&initial),
        Some("North"),
        Some(SUPPORT),
        Some(ACCOUNT),
    );
    let updated = (
        Some("Tomorrow"),
        Some(&refreshed),
        Some("South"),
        None,
        Some(NEW_ACCOUNT),
    );
    let support_only = (
        Some("In feed"),
        Some(&initial),
        Some("North"),
        Some(SUPPORT),
        None,
    );
    let empty = (None, None, None, None, None);
    for (index, ((notice, usage, title, support, account), failed)) in [
        (imported, false),
        (updated, false),
        (updated, true),
        (updated, true),
        (empty, false),
        (support_only, false),
        (empty, false),
    ]
    .into_iter()
    .enumerate()
    {
        let previous = std::fs::read(&path).unwrap();
        let before = list_subscriptions(&harness.client).await;
        if index > 0 {
            let result = harness
                .client
                .request(Request::RefreshSubscription { id: id.clone() })
                .await;
            assert_eq!(result.is_err(), failed, "step {index}: {result:?}");
            if let Err(error) = result {
                assert!(!serde_json::to_string(&error)
                    .unwrap()
                    .contains("example.invalid"));
            }
        }
        let views = list_subscriptions(&harness.client).await;
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].id, id);
        assert_eq!(views[0].announcement.as_deref(), notice, "step {index}");
        assert_eq!(views[0].profile_title.as_deref(), title, "step {index}");
        assert_eq!(views[0].support_url.as_deref(), support, "step {index}");
        assert_eq!(
            views[0].profile_web_page_url.as_deref(),
            account,
            "step {index}"
        );
        assert_eq!(views[0].usage.as_ref(), usage, "step {index}");
        assert_eq!(views[0].node_count, 1);
        let bytes = std::fs::read(&path).unwrap();
        if failed {
            assert_eq!(
                views, before,
                "failed refresh changed subscription metadata"
            );
            assert!(
                bytes == previous,
                "failed refresh rewrote the cached subscription"
            );
        }
        let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(saved[0].get("last_error").is_none());
        assert_eq!(saved[0]["announcement"].as_str(), notice);
        assert_eq!(saved[0]["profile_title"].as_str(), title);
        assert_eq!(saved[0]["support_url"].as_str(), support);
        assert_eq!(saved[0]["profile_web_page_url"].as_str(), account);
        assert_eq!(saved[0]["usage"], serde_json::json!(usage));
        assert_eq!(saved[0]["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(saved[0]["nodes"][0]["original_link"], LINK);
    }
    let Response::Logs { logs } = harness
        .client
        .request(Request::TailLogs { lines: 50 })
        .await
        .unwrap()
    else {
        panic!("expected logs")
    };
    assert!(!logs
        .iter()
        .any(|line| line.message.contains("example.invalid")));
    harness.shutdown().await;
}

/// On download failure, report the error without the path or query from the subscription URL. They
/// often contain account tokens. subs::redact_url permits only scheme://host/...
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_subscription_failure_never_leaks_the_url() {
    let harness = ControlHarness::start("subs-fail", None).await;
    assert!(
        list_subscriptions(&harness.client).await.is_empty(),
        "expected an empty list without a local file or added subscriptions"
    );

    // Use an unused loopback port to produce a connection failure. Include a token in the path and
    // query to verify redaction.
    let url = "http://127.0.0.1:1/sub?token=SECRET-TOKEN-1234";
    let error = harness
        .client
        .request(Request::AddSubscription {
            url: url.to_string(),
        })
        .await
        .expect_err("unreachable subscription URL must fail");
    assert_eq!(
        error.code,
        ErrorCode::Io,
        "fetch failure must be reported as Io: {error:?}"
    );

    // curl currently reports only the host and port for connection failures. Keep the assertions so
    // future fetch implementations or error formats cannot expose the full URL.
    assert!(
        !error.message.contains(url),
        "error message must omit the full URL: {error:?}"
    );
    assert!(
        !error.message.contains("SECRET-TOKEN-1234"),
        "error message must omit the query token: {error:?}"
    );
    assert!(
        !error.message.contains("/sub"),
        "error message must omit the path: {error:?}"
    );

    // A failed subscription must not leave a record that can never be fetched.
    assert!(
        list_subscriptions(&harness.client).await.is_empty(),
        "failed fetch must not persist a subscription record"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn malformed_local_file_warns_without_logging_its_contents() {
    let harness = ControlHarness::start("bad-local", Some("{test-secret")).await;
    let Response::Logs { logs } = harness
        .client
        .request(Request::TailLogs { lines: 50 })
        .await
        .unwrap()
    else {
        panic!("expected logs")
    };
    assert!(logs.iter().any(
        |line| line.level == LogLevel::Warn && line.message.contains("local subscription file")
    ));
    assert!(!logs.iter().any(|line| line.message.contains("test-secret")));
    assert!(list_nodes(&harness.client).await.is_empty());
    harness.shutdown().await;
}

#[tokio::test]
async fn legacy_subscription_errors_are_ignored_and_dropped_on_save() {
    let dir = temp_dir("subs-legacy-error");
    let path = dir.join("subscriptions.json");
    let saved = json!([{
        "id": "old", "url": "https://example.invalid/sub", "fetched_at_ms": 123,
        "last_error": {"code": "io", "message": "stale failure"}
    }]);
    std::fs::write(&path, saved.to_string()).unwrap();
    let harness = ControlHarness::start_in(dir).await;
    let client = &harness.client;
    let views = list_subscriptions(client).await;
    assert_eq!(views[0].fetched_at_ms, Some(123));
    let Response::Logs { logs } = client
        .request(Request::TailLogs { lines: 50 })
        .await
        .unwrap()
    else {
        panic!("expected logs")
    };
    assert!(!logs
        .iter()
        .any(|line| line.message.contains("stale failure")));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved.to_string());

    let (origin, _) = start_subscription_server("trojan://fake@node.example:443#Portal".into());
    add_subscription(client, &format!("http://{origin}/sub")).await;
    let records: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(records[0]["id"], "old");
    assert_eq!(records[0]["fetched_at_ms"], 123);
    assert!(records[0].get("last_error").is_none());
    harness.shutdown().await;
}

/// If a saved local record exists but its --subscription-file no longer does, remove both the
/// record and its nodes.
/// Regression: loading a saved catalog before reading a missing or invalid file could leave its
/// nodes in the catalog after removing the subscription on every restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saved_local_subscription_is_pruned_when_the_file_is_gone() {
    // Write the daemon's on-disk representation.
    let saved = r#"[
      {
        "id": "local",
        "url": "/tmp/removed-subscription-directory/subscription.txt",
        "fetched_at_ms": 1700000000000,
        "nodes": [
          {
            "id": "stale-node",
            "name": "stale-node",
            "protocol": "vless",
            "endpoint": "127.0.0.1:443",
            "outbound": { "protocol": "vless" }
          }
        ],
        "last_error": null
      }
    ]"#;
    let dir = temp_dir("subs-stale");
    std::fs::write(dir.join("subscriptions.json"), saved).unwrap();
    let harness = ControlHarness::start_in(dir).await;

    assert!(
        list_subscriptions(&harness.client).await.is_empty(),
        "remove the local record when the subscription file no longer exists"
    );
    let nodes = list_nodes(&harness.client).await;
    assert!(
        nodes.is_empty(),
        "nodes must not outlive their subscription record: {nodes:?}"
    );

    harness.shutdown().await;
}

#[tokio::test]
async fn failed_startup_reads_protect_both_files_until_they_can_be_loaded() {
    let dir = temp_dir("unreadable-portals");
    let manual = dir.join("imported-nodes.json");
    let remote = dir.join("subscriptions.json");
    let local = "trojan://fake@local.example:443#Local";
    std::fs::write(dir.join("subscription.txt"), local).unwrap();
    std::fs::write(&manual, "[").unwrap();
    std::fs::write(&remote, "[").unwrap();
    let harness = ControlHarness::start_in(dir).await;
    let client = &harness.client;
    let import = Request::ImportNodes {
        payload: "trojan://fake@manual.example:443#New".into(),
    };
    let (origin, _) =
        start_subscription_server("trojan://fake@remote.example:443#NewRemote".into());
    let url = format!("http://{origin}/feed");
    for request in [
        import.clone(),
        Request::AddSubscription { url: url.clone() },
    ] {
        assert_eq!(
            client.request(request).await.unwrap_err().code,
            ErrorCode::Io
        );
    }
    assert_eq!(std::fs::read_to_string(&manual).unwrap(), "[");
    assert_eq!(std::fs::read_to_string(&remote).unwrap(), "[");
    assert_eq!(list_nodes(client).await[0].name, "Local");

    // Restore the original files while the daemon is still running.
    let old = tp_subs::parse_links("trojan://fake@old.example:443#Old").unwrap();
    std::fs::write(&manual, serde_json::to_vec(&old).unwrap()).unwrap();
    let remote_nodes = tp_subs::parse_links("trojan://fake@saved.example:443#OldRemote").unwrap();
    let saved = serde_json::json!([{"id":"previous","url":url,"nodes":remote_nodes}]);
    std::fs::write(&remote, saved.to_string()).unwrap();
    client.request(import).await.unwrap();
    add_subscription(client, &url).await;
    assert_eq!(list_subscriptions(client).await.len(), 3);
    let mut names: Vec<_> = list_nodes(client)
        .await
        .into_iter()
        .map(|n| n.name)
        .collect();
    names.sort();
    assert_eq!(names, ["Local", "New", "NewRemote", "Old", "OldRemote"]);
    for (path, count) in [(manual, 2), (remote, 3)] {
        let records: Vec<serde_json::Value> =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(records.len(), count);
    }
    harness.shutdown().await;
}

#[tokio::test]
async fn ambiguous_subscription_changes_preserve_the_selection_and_saved_file() {
    let dir = temp_dir("duplicate-subs");
    let path = dir.join("subscriptions.json");
    let nodes = tp_subs::parse_links("trojan://fake@shared.example:443#Shared").unwrap();
    let saved = json!([
        {"id":"same","url":"http://127.0.0.1:1/old"},
        {"id":"same","url":"http://127.0.0.1:1/new","nodes":nodes}
    ])
    .to_string();
    std::fs::write(&path, &saved).unwrap();
    let harness = ControlHarness::start_in(dir).await;
    let client = &harness.client;
    client.request(select_node(&nodes[0].id)).await.unwrap();
    let id = SubscriptionId::new("same");
    for request in [
        Request::ShareLink {
            target: PortalTarget::Subscription(id.clone()),
        },
        Request::RefreshSubscription { id: id.clone() },
        Request::DeleteSubscription { id },
    ] {
        assert_eq!(
            client.request(request).await.unwrap_err().code,
            ErrorCode::Conflict
        );
    }
    assert_eq!(std::fs::read_to_string(path).unwrap(), saved);
    assert!(
        matches!(client.request(Request::GetSettings).await.unwrap(),
        Response::Settings(settings) if settings.selected_node.as_ref() == Some(&nodes[0].id))
    );
    harness.shutdown().await;
}

#[tokio::test]
async fn shared_ids_follow_source_order_independently_of_subscription_listing() {
    let harness = ControlHarness::start("priority", None).await;
    let client = &harness.client;
    let link = |password: &str| format!("trojan://{password}@shared.example:443#Shared");
    client
        .request(Request::ImportNodes {
            payload: link("manual"),
        })
        .await
        .unwrap();
    let (origin, _) = start_subscription_server(link("remote"));
    let id = add_subscription(client, &format!("http://{origin}/sub")).await;
    assert_eq!(list_nodes(client).await[0].source, Some(NodeSource::Manual));
    client
        .request(Request::RefreshSubscription { id: id.clone() })
        .await
        .unwrap();
    assert_eq!(list_nodes(client).await[0].source, Some(NodeSource::Manual));

    let saved = temp_dir("priority-restart");
    for file in ["imported-nodes.json", "subscriptions.json"] {
        std::fs::copy(harness.dir.join(file), saved.join(file)).unwrap();
    }
    harness.shutdown().await;
    std::fs::write(saved.join("subscription.txt"), link("local")).unwrap();
    let restarted = ControlHarness::start_in(saved).await;
    let subscriptions = list_subscriptions(&restarted.client).await;
    assert_eq!(subscriptions[0].id, id);
    assert_eq!(subscriptions[1].id.as_str(), "local");
    let nodes = list_nodes(&restarted.client).await;
    assert_eq!(nodes.len(), 1);
    assert_eq!(
        nodes[0].source,
        Some(NodeSource::Subscription {
            id: SubscriptionId::new("local")
        })
    );
    restarted.shutdown().await;
}

#[tokio::test]
async fn deleting_shared_subscription_preserves_the_other_source_and_its_selection() {
    let harness = ControlHarness::start("delete-shared", None).await;
    let client = &harness.client;
    let (origin, _) = start_subscription_server("trojan://fake@shared.example:443#First".into());
    let url = format!("http://{origin}/feed");
    let first_id = add_subscription(client, &url).await;
    let second_id = add_subscription(client, &url).await;
    let nodes = list_nodes(client).await;
    assert_eq!(nodes.len(), 1);
    let node_id = nodes[0].id.clone();
    let second = NodeSource::Subscription {
        id: second_id.clone(),
    };
    let Response::Nodes { nodes: filtered } = client
        .request(Request::ListNodes {
            source: Some(second.clone()),
        })
        .await
        .unwrap()
    else {
        panic!("expected nodes from second subscription")
    };
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].source, Some(second));
    let select = select_node(&node_id);
    client.request(select.clone()).await.unwrap();
    let single = Request::DeleteNode {
        node_id: node_id.clone(),
    };
    assert_eq!(
        client.request(single).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    let delete = |id| Request::DeleteSubscription { id };
    client.request(delete(first_id.clone())).await.unwrap();
    // The full catalog now matches the second subscription's original view.
    assert_eq!(list_nodes(client).await, filtered);
    let settings = harness.dir.join("settings.json");
    assert_eq!(
        tp_settings::load(&settings).unwrap().selected_node,
        Some(node_id)
    );
    client.request(delete(second_id.clone())).await.unwrap();
    assert_eq!(tp_settings::load(&settings).unwrap().selected_node, None);
    assert_eq!(
        std::fs::read_to_string(harness.dir.join("subscriptions.json")).unwrap(),
        "[]"
    );
    assert_eq!(
        client.request(select).await.unwrap_err().code,
        ErrorCode::NotFound
    );

    // A delayed request for an old ID must not touch the new subscription.
    let replacement = add_subscription(client, &url).await;
    for id in [first_id, second_id] {
        assert_eq!(
            client.request(delete(id)).await.unwrap_err().code,
            ErrorCode::NotFound
        );
    }
    assert_eq!(list_subscriptions(client).await[0].id, replacement);
    harness.shutdown().await;
}

#[tokio::test]
async fn oversized_import_reply_does_not_commit_nodes() {
    let harness = ControlHarness::start("import-size", None).await;
    // A long label fits in a request but expands when encoded in a base64url ID.
    let payload = format!("trojan://fake@manual.example:443#{}", "a".repeat(800_000));
    let error = harness
        .client
        .request(Request::ImportNodes { payload })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
    assert!(!harness.dir.join("imported-nodes.json").exists());
    assert!(list_nodes(&harness.client).await.is_empty());
    harness.shutdown().await;
}

#[tokio::test]
async fn sharing_keeps_a_near_limit_catalog_readable() {
    let harness = ControlHarness::start("share-list", None).await;
    let client = &harness.client;
    let payload = (0..6700)
        .map(|i| format!("trojan://fake@demo.example:443#Portal{i:05}"))
        .collect::<Vec<_>>()
        .join("\n");
    client
        .request(Request::ImportNodes { payload })
        .await
        .unwrap();
    let picker = list_nodes(client).await;
    assert_eq!(picker.len(), 6700);
    assert!(picker.iter().all(|node| !node.shareable));
    let request = Request::ListNodes {
        source: Some(NodeSource::Manual),
    };
    let Response::Nodes { nodes } = client.request(request).await.unwrap() else {
        panic!("expected manual nodes");
    };
    assert_eq!(nodes.len(), picker.len());
    assert!(nodes.iter().all(|node| node.shareable));
    harness.shutdown().await;
}

#[tokio::test]
async fn oversized_share_returns_an_error_without_dropping_the_client() {
    let harness = ControlHarness::start("share-size", None).await;
    let client = &harness.client;
    let payload = format!(
        "trojan://fake@demo.example:443?extra={}#A",
        "a".repeat(tp_contract::MAX_FRAME_BYTES as usize - 150)
    );
    client
        .request(Request::ImportNodes { payload })
        .await
        .unwrap();
    let nodes = list_nodes(client).await;
    let target = PortalTarget::Portal(nodes[0].id.clone());
    let error = client
        .request(Request::ShareLink { target })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidRequest);
    assert_eq!(list_nodes(client).await, nodes);
    harness.shutdown().await;
}

#[tokio::test]
async fn failed_delete_keeps_the_portal_and_reflects_each_saved_change() {
    let harness = ControlHarness::start("delete-failed", None).await;
    let client = &harness.client;
    client
        .request(Request::ImportNodes {
            payload: "trojan://fake@manual.example:443#Manual".into(),
        })
        .await
        .unwrap();
    let nodes = list_nodes(client).await;
    let node_id = nodes[0].id.clone();
    client.request(select_node(&node_id)).await.unwrap();
    let settings = harness.dir.join("settings.json");
    let catalog = harness.dir.join("imported-nodes.json");
    let original = std::fs::read(&catalog).unwrap();
    let delete = Request::DeleteNode {
        node_id: node_id.clone(),
    };
    // Block each atomic rename in turn. Only the second failure leaves the portal unselected.
    for (path, expected) in [(&settings, Some(node_id)), (&catalog, None)] {
        let backup = path.with_extension("original");
        std::fs::rename(path, &backup).unwrap();
        std::fs::create_dir(path).unwrap();
        assert_eq!(
            client.request(delete.clone()).await.unwrap_err().code,
            ErrorCode::Io
        );
        std::fs::remove_dir(path).unwrap();
        std::fs::rename(backup, path).unwrap();

        let saved = tp_settings::load(&settings).unwrap();
        assert_eq!(saved.selected_node, expected);
        assert_eq!(
            client.request(Request::GetSettings).await.unwrap(),
            Response::Settings(saved.view())
        );
        assert_eq!(std::fs::read(&catalog).unwrap(), original);
        assert_eq!(list_nodes(client).await, nodes);
    }
    harness.shutdown().await;
}

/// Exercise the generated DNS path without a utun, system DNS changes or public resolvers.
#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn tunnel_dns_through_vless() {
    check_tunnel_dns("vless").await;
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn tunnel_dns_through_http_connect() {
    check_tunnel_dns("http").await;
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn tunnel_dns_through_tcp_only_socks() {
    check_tunnel_dns("socks").await;
}

async fn check_tunnel_dns(protocol: &str) {
    let dir = temp_dir(&format!("tunnel-dns-{protocol}"));
    // DNS needs the same port on both transports. A free TCP port may have a UDP owner.
    let dns_port = || {
        (0..100)
            .map(|_| free_port())
            .find(|port| std::net::UdpSocket::bind(("127.0.0.1", *port)).is_ok())
            .expect("free TCP and UDP port")
    };
    let resolver = SocketAddr::from(([127, 0, 0, 1], dns_port()));
    let udp = UdpSocket::bind(resolver).await.unwrap();
    let tcp = TcpListener::bind(resolver).await.unwrap();
    let port = free_port();
    let tcp_only = matches!(protocol, "http" | "socks");
    let (listener, proxy) = if tcp_only {
        (
            if protocol == "socks" {
                json!({"udp":false})
            } else {
                json!({})
            },
            json!({"servers":[{"address":"server.test.","port":port}]}),
        )
    } else {
        (
            json!({"clients":[{"id":UUID_1}],"decryption":"none"}),
            json!({"vnext":[{"address":"server.test.","port":port,
              "users":[{"id":UUID_1,"encryption":"none"}]}]}),
        )
    };
    // Refuse the IPv6 destination before redirecting so every query must use
    // the IPv4 upstream, including records that bypass Xray's DNS cache.
    let server = start_server(
        &dir,
        json!({
            "inbounds":[{"listen":"127.0.0.1","port":port,"protocol":protocol,"settings":listener}],
            "routing":{"rules":[{"type":"field","ip":["127.0.0.1"],"port":53,"outboundTag":"resolver"}]},
            "outbounds":[{"protocol":"blackhole"},{"tag":"resolver","protocol":"freedom","settings":{
                "redirect":resolver,
                "finalRules":[{"action":"allow","ip":["127.0.0.1"],"port":resolver.port()}]
            }}]
        }),
        &[port],
    )
    .await;

    let listen = dns_port();
    let selected = tp_xrayconf::OutboundSpec {
        node_id: NodeId::new("dns-test"),
        sniffing: None,
        tcp_rules: Vec::new(),
        outbound: json!({
            "outbounds":[{"tag":"pool-1","protocol":protocol,"settings":proxy,
                "streamsettings":{"SockOpt":{"domainstrategy":"AsIs"}}}],
            "routing":{"balancers":[{"tag":"auto","selector":["pool-"]}]}
        }),
    };
    let config = tp_xrayconf::generate_tun(&tp_xrayconf::TunConfigInputs {
        dns: tp_xrayconf::SessionDns {
            profile: None,
            pins: [("server.test.".into(), vec!["127.0.0.1".parse().unwrap()])].into(),
        },
        api_socket: dir.join("dns.sock"),
        selected,
        log_level: tp_contract::model::SettingsView::default().log_level,
        addresses: vec!["198.18.0.1/15".into()],
        gateway: "198.18.0.1".into(),
        mtu: 1420,
        dns_server_addr: std::net::Ipv6Addr::LOCALHOST.into(),
        dns_upstream: resolver.ip(),
        physical_interface: "lo0".into(),
    })
    .unwrap();
    let mut config: serde_json::Value = serde_json::from_str(&config).unwrap();
    // Replace only the packet source. Fail unmatched traffic instead of falling back
    // to the first group member if a generated routing rule is missing.
    config["inbounds"][0] = json!({"tag":tp_xrayconf::TUN_TAG,"protocol":"dokodemo-door",
        "listen":"127.0.0.1","port":listen,
        "settings":{"address":"::1","port":53,"network":"tcp,udp"}});
    config["outbounds"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"tag":"deny","protocol":"blackhole"}));
    let client = start_server(&dir, config, &[listen]).await;
    let mut logs = client.logs();
    let address = SocketAddr::from(([127, 0, 0, 1], listen));
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();

    // Keep a single client socket across query types.
    let query = |name: &[u8], kind: u8, id: u8| {
        let mut bytes = vec![0, id, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, name.len() as u8];
        bytes.extend(name);
        bytes.extend(b"\x04test\0");
        bytes.extend([0, kind, 0, 1]);
        bytes
    };
    let answer = |request: &[u8], question: &[u8], records: &[&[u8]]| {
        // Preserve the upstream transaction ID, skipping any EDNS options.
        assert_eq!(&request[12..question.len()], &question[12..]);
        let mut reply = request[..2].to_vec();
        let flags: u16 = if records.is_empty() { 0x8182 } else { 0x8180 }; // SERVFAIL or success
        reply.extend(flags.to_be_bytes());
        reply.extend(1_u16.to_be_bytes());
        reply.extend((records.len() as u16).to_be_bytes());
        reply.extend([0; 4]);
        reply.extend(&question[12..]);
        for &data in records {
            reply.extend([0xc0, 12]); // Compressed pointer to the name in the question.
            reply.extend(&question[question.len() - 4..]); // Type and class.
            reply.extend(60_u32.to_be_bytes());
            reply.extend((data.len() as u16).to_be_bytes());
            reply.extend(data);
        }
        reply
    };
    let respond = async |question: &[u8], records: &[&[u8]], over_tcp: bool| {
        let mut buf = [0; 512];
        if over_tcp {
            let (mut upstream, _) = tcp.accept().await.unwrap();
            let n = upstream.read_u16().await.unwrap() as usize;
            upstream.read_exact(&mut buf[..n]).await.unwrap();
            let reply = answer(&buf[..n], question, records);
            upstream.write_u16(reply.len() as u16).await.unwrap();
            upstream.write_all(&reply).await.unwrap();
            reply
        } else {
            let (n, peer) = udp.recv_from(&mut buf).await.unwrap();
            let reply = answer(&buf[..n], question, records);
            udp.send_to(&reply, peer).await.unwrap();
            reply
        }
    };
    let ipv4 = &[192, 0, 2, 7][..];
    let ipv6 = &[0x20; 16][..];
    let https = &[0, 1, 0][..];
    tokio::time::timeout(CONNECT_DEADLINE, async {
        let mut buf = [0; 2048];
        // App queries share Xray's static endpoint pins. No upstream answer is available yet.
        let pinned = query(b"server", 1, 42);
        socket.send_to(&pinned, address).await.unwrap();
        let n = socket.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[..2], &pinned[..2]);
        assert!(buf[..n].ends_with(&[127, 0, 0, 1]));

        for (kind, name, data) in [
            (1, &b"shop"[..], Some(ipv4)),
            (28, b"shop", Some(ipv6)),
            (16, b"shop", Some(&b"\x02ok"[..])),
            (1, b"failure", None),
        ] {
            let question = query(name, kind, if data.is_none() { 99 } else { kind });
            socket.send_to(&question, address).await.unwrap();
            let over_tcp = matches!(kind, 1 | 28) || tcp_only;
            let reply = respond(&question, data.as_slice(), over_tcp).await;
            let n = socket.recv(&mut buf).await.unwrap();
            assert!(n >= 12);
            assert_eq!(&buf[..2], &question[..2]);
            match data {
                None => assert_eq!(buf[3] & 15, 2),                    // SERVFAIL
                Some(_) if kind == 16 => assert_eq!(&buf[..n], reply), // TXT
                Some(data) => assert!(buf[..n].ends_with(data)),
            }
        }

        // Repeating the A and AAAA lookups over TCP must hit the cache without another upstream answer.
        let mut stream = TcpStream::connect(address).await.unwrap();
        // A fresh answer larger than Xray's 1350-byte EDNS retry must arrive intact.
        let addresses: Vec<_> = (1..=85).map(|i| [192, 0, 2, i]).collect();
        let large: Vec<_> = addresses.iter().map(|ip| ip.as_slice()).collect();
        for (name, kind, id, records) in [
            (&b"shop"[..], 1, 101, &[ipv4][..]),
            (b"shop", 28, 102, &[ipv6]),
            (b"large", 1, 103, large.as_slice()),
            (b"shop", 65, 104, &[https]),
        ] {
            let question = query(name, kind, id);
            stream.write_u16(question.len() as u16).await.unwrap();
            stream.write_all(&question).await.unwrap();
            if name == b"large" || kind == 65 {
                respond(&question, records, true).await;
            }
            let n = stream.read_u16().await.unwrap() as usize;
            stream.read_exact(&mut buf[..n]).await.unwrap();
            assert_eq!(&buf[..2], &question[..2]);
            assert_eq!(u16::from_be_bytes([buf[6], buf[7]]) as usize, records.len());
            if kind == 65 {
                assert_eq!(&buf[..n], answer(&question, &question, records));
            } else {
                for &ip in records {
                    assert!(buf[..n].windows(ip.len()).any(|bytes| bytes == ip));
                }
            }
        }
    })
    .await
    .expect("DNS over the loopback proxy");
    client.stop().await.unwrap();
    server.stop().await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();

    // This is the same stream the daemon forwards to TailLogs and subscribers.
    loop {
        let line = match logs.recv().await {
            Ok(line) => line,
            Err(RecvError::Closed) => break,
            Err(RecvError::Lagged(_)) => panic!("missed Xray logs"),
        };
        for private in ["shop.test", "failure.test", "large.test", "192.0.2.7"] {
            assert!(
                !line.message.contains(private),
                "DNS data in default Xray logs"
            );
        }
    }
}

fn tcp_profile(port: u16, group: bool) -> serde_json::Value {
    let mut profile = json!({
        "remarks":if group {"Balanced"} else {"Single"},
        "inbounds":[{"protocol":"socks","sniffing":{"enabled":true,"routeOnly":true,"destOverride":["http","tls"]}}],
        "outbounds":[
            {"protocol":"http","tag":"pool-1","settings":{"servers":[{"address":"127.0.0.1","port":port}]}},
            {"protocol":"freedom","tag":"outside","settings":{"domainStrategy":"UseIP"}},
            {"protocol":"blackhole","tag":"reject","settings":{"response":{"type":"http"}}}
        ],
        "routing":{"domainStrategy":"IPIfNonMatch","domainMatcher":"hybrid","rules":[
            {"type":"field","network":"udp","port":"443","outboundTag":"reject"},
            {"type":"field","domain":["full:blocked.direct.test"],"outboundTag":"reject"},
            {"type":"field","domain":["domain:direct.test"],"outboundTag":"outside"}
        ]}
    });
    if group {
        profile["routing"]["balancers"] = json!([{"tag":"auto","selector":["pool-"]}]);
        profile["routing"]["rules"]
            .as_array_mut()
            .unwrap()
            .push(json!({"network":"tcp,udp","balancerTag":"auto"}));
    }
    profile
}

async fn routing_sources(client: &tp_ipc::Client) -> Vec<ProviderSource> {
    let Response::Routing { sources, .. } = client.request(Request::GetRouting).await.unwrap()
    else {
        panic!("expected routing sources")
    };
    sources
}

#[tokio::test]
async fn routing_sources_follow_content_not_position_and_off_keeps_local_rules() {
    let (addr, _) = subscription_responses(|index| {
        let one = tcp_profile(18443, false);
        let mut other = tcp_profile(18444, false);
        other["remarks"] = json!("Other");
        other["routing"]["rules"][2]["domain"] = json!(["full:other.test"]);
        let same = tcp_profile(18445, true);
        let body = if index == 0 {
            json!([one, same, other])
        } else {
            json!([other, same, one])
        };
        format!("200 OK\r\n\r\n{body}")
    });
    let h = ControlHarness::start("routing-sets", None).await;
    let client = &h.client;
    let id = add_subscription(client, &format!("http://{addr}")).await;
    let sources = routing_sources(client).await;
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].portal.as_deref(), Some("Single"));
    assert_eq!(sources[1].portal.as_deref(), Some("Other"));
    assert!(sources.iter().all(|s| !s.selected));
    let source = sources[1].source.clone();
    let preview = Request::ListProviderRules {
        source: source.clone(),
        offset: 1,
    };
    let Response::ProviderRules { rules, total } = client.request(preview.clone()).await.unwrap()
    else {
        panic!()
    };
    assert_eq!(total, 2);
    assert_eq!(rules[0].target, "other.test");
    assert_eq!(rules[0].kind, RuleKind::Exact);
    assert_eq!(rules[0].route, Route::Direct);
    client
        .request(Request::SetRoutingSource {
            source: Some(source),
        })
        .await
        .unwrap();
    client
        .request(Request::RefreshSubscription { id: id.clone() })
        .await
        .unwrap();
    assert_eq!(
        client.request(preview).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    let sources = routing_sources(client).await;
    assert!(sources[0].selected && !sources[1].selected);
    assert_eq!(sources[0].portal.as_deref(), Some("Other"));

    let local = LocalRule {
        kind: LocalKind::Exact,
        target: "OTHER.TEST.".into(),
        route: Route::Block,
    };
    let add = Request::AddLocalRule {
        rule: local.clone(),
    };
    client.request(add.clone()).await.unwrap();
    assert_eq!(
        client.request(add).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    let check = Request::CheckDomain {
        domain: "other.test".into(),
        mode: RunMode::Proxy,
    };
    let Response::DomainCheck { decision } = client.request(check.clone()).await.unwrap() else {
        panic!()
    };
    assert_eq!(decision.origin, RuleOrigin::Local);
    assert_eq!(decision.route, Some(Route::Block));
    assert_eq!(decision.overrides, Some(Route::Direct));
    assert_eq!(decision.source.as_ref(), Some(&sources[0].source));
    client
        .request(Request::SetRoutingSource { source: None })
        .await
        .unwrap();
    let Response::DomainCheck { decision } = client.request(check.clone()).await.unwrap() else {
        panic!()
    };
    assert_eq!(decision.route, Some(Route::Block));
    assert_eq!(decision.overrides, None);
    assert_eq!(decision.source, None);
    client
        .request(Request::SetRoutingSource {
            source: Some(sources[0].source.clone()),
        })
        .await
        .unwrap();
    client
        .request(Request::DeleteSubscription { id })
        .await
        .unwrap();
    let h = ControlHarness::start_in(h.restart_dir().await).await;
    assert!(routing_sources(&h.client).await.is_empty());
    let Response::DomainCheck { decision } = h.client.request(check.clone()).await.unwrap() else {
        panic!()
    };
    assert_eq!(decision.route, Some(Route::Block));
    h.client
        .request(Request::RemoveLocalRules { rules: vec![local] })
        .await
        .unwrap();
    let Response::DomainCheck { decision } = h.client.request(check).await.unwrap() else {
        panic!()
    };
    assert_eq!(decision.origin, RuleOrigin::Default);
    h.shutdown().await;
}

#[tokio::test]
async fn failed_rule_save_keeps_memory_unchanged_and_allows_retry() {
    let h = ControlHarness::start("rule-save", None).await;
    let path = h.dir.join("settings.json");
    let add = Request::AddLocalRule {
        rule: LocalRule {
            kind: LocalKind::Exact,
            target: "bücher.test".into(),
            route: Route::Block,
        },
    };
    std::fs::create_dir(&path).unwrap();
    assert_eq!(
        h.client.request(add.clone()).await.unwrap_err().code,
        ErrorCode::Io
    );
    assert!(matches!(
        h.client.request(Request::GetRouting).await.unwrap(),
        Response::Routing { local_rules, unconfirmed: false, .. } if local_rules.is_empty()
    ));
    std::fs::remove_dir(&path).unwrap();
    h.client.request(add).await.unwrap();
    check_proxy_route(
        &h.client,
        " BÜCHER。Test. ",
        RuleOrigin::Local,
        Route::Block,
    )
    .await;
    let saved = tp_settings::load(&path).unwrap();
    assert_eq!(saved.local_rules[0].target, "xn--bcher-kva.test");
    h.shutdown().await;
}

#[tokio::test]
async fn missing_local_geo_groups_can_be_removed_but_not_added() {
    let dir = temp_dir("missing-geo");
    let settings = tp_settings::Settings {
        local_rules: [LocalKind::Geosite, LocalKind::Geoip]
            .map(|kind| LocalRule {
                kind,
                target: "missing".into(),
                route: Route::Block,
            })
            .into(),
        ..Default::default()
    };
    tp_settings::save(&dir.join("settings.json"), &settings).unwrap();
    let h = ControlHarness::start_in(dir).await;
    let client = &h.client;
    assert!(client
        .hello()
        .capabilities
        .contains(&Capability::RemoveLocalRules));
    let mut stale = settings.local_rules.clone();
    stale[1].route = Route::Direct;
    let error = client
        .request(Request::RemoveLocalRules { rules: stale })
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::NotFound);
    let Response::Routing { local_rules, .. } = client.request(Request::GetRouting).await.unwrap()
    else {
        panic!()
    };
    assert_eq!(local_rules, settings.local_rules);
    assert_eq!(
        tp_settings::load(&h.dir.join("settings.json"))
            .unwrap()
            .local_rules,
        settings.local_rules
    );
    client
        .request(Request::RemoveLocalRules { rules: local_rules })
        .await
        .unwrap();
    for rule in settings.local_rules {
        let error = client
            .request(Request::AddLocalRule { rule })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
    }
    assert!(tp_settings::load(&h.dir.join("settings.json"))
        .unwrap()
        .local_rules
        .is_empty());
    h.shutdown().await;
}

#[tokio::test]
async fn routing_preview_lists_ip_targets_but_domain_check_cannot_resolve_them() {
    let mut profile = tcp_profile(18443, false);
    profile["routing"]["rules"] = json!([
        {"ip":["127.0.0.1", "127.0.0.0/30"], "outboundTag":"outside"}
    ]);
    let (addr, _) = start_subscription_server(json!([profile]).to_string());
    let h = ControlHarness::start("routing-ip", None).await;
    add_subscription(&h.client, &format!("http://{addr}")).await;
    let source = routing_sources(&h.client).await.pop().unwrap().source;
    let preview = Request::ListProviderRules {
        source: source.clone(),
        offset: 0,
    };
    let Response::ProviderRules { rules, total } = h.client.request(preview).await.unwrap() else {
        panic!()
    };
    assert_eq!(total, 2);
    assert_eq!(rules[0].kind, RuleKind::Ip);
    assert_eq!(rules[0].target, "127.0.0.1");
    assert_eq!(rules[1].kind, RuleKind::Cidr);
    assert_eq!(rules[1].target, "127.0.0.0/30");
    h.client
        .request(Request::SetRoutingSource {
            source: Some(source),
        })
        .await
        .unwrap();
    let check = Request::CheckDomain {
        domain: "example.test".into(),
        mode: RunMode::Tun,
    };
    let Response::DomainCheck { decision } = h.client.request(check).await.unwrap() else {
        panic!()
    };
    assert_eq!(decision.origin, RuleOrigin::DependsOnIp);
    assert_eq!(decision.route, None);
    // A proxy request for a hostname supplies no destination IP.
    check_proxy_route(
        &h.client,
        "example.test",
        RuleOrigin::Default,
        Route::SelectedProxy,
    )
    .await;
    h.shutdown().await;
}

#[tokio::test]
async fn routing_preview_pages_preserve_order_and_all_targets() {
    let mut profile = tcp_profile(18443, false);
    let names: Vec<_> = (0..3842).map(|i| format!("domain:host-{i}.test")).collect();
    profile["routing"]["rules"][2]["domain"] = json!(names);
    let (addr, _) = start_subscription_server(json!([profile]).to_string());
    let h = ControlHarness::start("routing-pages", None).await;
    add_subscription(&h.client, &format!("http://{addr}")).await;
    let source = routing_sources(&h.client).await.pop().unwrap().source;
    let mut offset = 0;
    while offset < 3843 {
        let Response::ProviderRules { rules, total } = h
            .client
            .request(Request::ListProviderRules {
                source: source.clone(),
                offset,
            })
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(total, 3843);
        assert!(!rules.is_empty());
        for rule in rules {
            if offset == 0 {
                assert_eq!(rule.route, Route::Block);
            } else {
                assert_eq!(rule.target, format!("host-{}.test", offset - 1));
                assert_eq!(rule.kind, RuleKind::Subdomains);
            }
            offset += 1;
        }
    }
    assert_eq!(offset, 3843);
    h.shutdown().await;
}

#[tokio::test]
async fn off_cannot_confirm_a_revocation_while_the_saved_catalog_is_unreadable() {
    let h = ControlHarness::start("off-restore", Some("trojan://test@a.test:443")).await;
    let (feed, _) = start_subscription_server(tcp_profile(1, false).to_string());
    add_subscription(&h.client, &format!("http://{feed}")).await;
    let source = routing_sources(&h.client).await.pop().unwrap().source;
    h.client
        .request(Request::SetRoutingSource {
            source: Some(source),
        })
        .await
        .unwrap();
    let dir = h.restart_dir().await;
    let path = dir.join("subscriptions.json");
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, "[").unwrap();
    let h = ControlHarness::start_in(dir).await;
    let off = Request::SetRoutingSource { source: None };
    assert_eq!(
        h.client.request(off.clone()).await.unwrap_err().code,
        ErrorCode::Io
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"[");
    std::fs::write(&path, &saved).unwrap();
    assert_eq!(
        h.client.request(off.clone()).await.unwrap_err().code,
        ErrorCode::Io
    );
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    add_subscription(&h.client, &format!("http://{feed}/new")).await;
    assert!(routing_sources(&h.client).await[0].selected);
    h.client.request(off).await.unwrap();
    let h = ControlHarness::start_in(h.restart_dir().await).await;
    assert!(routing_sources(&h.client).await.iter().all(|s| !s.selected));
    h.shutdown().await;
}

#[tokio::test]
async fn tcp_routing_approval_follows_rules_across_refresh_and_restart() {
    let (addr, _) = subscription_responses(|index| {
        let mut profile = tcp_profile(18443, false);
        let mut other = tcp_profile(18444, false);
        other["remarks"] = json!("Other");
        other["inbounds"][0]["sniffing"]["enabled"] = json!(false);
        if index >= 2 {
            profile["routing"]["rules"][2]["domain"] = json!(["full:changed.test"]);
        }
        let body = if index == 0 {
            json!([profile, other])
        } else {
            json!([other, profile])
        };
        format!("200 OK\r\n\r\n{body}")
    });
    let mut h = ControlHarness::start("tcp-approval", None).await;
    let id = add_subscription(&h.client, &format!("http://{addr}")).await;
    let sources = routing_sources(&h.client).await;
    assert_eq!(sources.len(), 2);
    let initial = &sources[0];
    assert!(!initial.selected);
    assert_eq!(initial.portal.as_deref(), Some("Single"));
    let enable = Request::SetRoutingSource {
        source: Some(initial.source.clone()),
    };
    h.client.request(enable.clone()).await.unwrap();
    let refresh = Request::RefreshSubscription { id };
    for expected in [true, false] {
        let Response::Ok { warning } = h.client.request(refresh.clone()).await.unwrap() else {
            panic!()
        };
        assert_eq!(warning.is_some(), !expected);
        h = ControlHarness::start_in(h.restart_dir().await).await;
        let sources = routing_sources(&h.client).await;
        assert_eq!(sources.len(), 2);
        assert!(!sources[0].selected);
        assert_eq!(sources[1].selected, expected);
    }
    assert_eq!(
        h.client.request(enable).await.unwrap_err().code,
        ErrorCode::Conflict
    );
    h.shutdown().await;
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn tunnel_split_rules_drop_udp_443_but_keep_tcp_and_other_udp() {
    use tp_contract::model::{TcpAction, TcpMatch, TcpRule};
    let temp = private_dir("tunnel-udp443");
    let dir = temp.path();
    let (origin, http) = start_origin().await;
    let udp = UdpSocket::bind(origin).await.unwrap();
    for split in [false, true] {
        let port = free_port();
        let socks = SocketAddr::from(([127, 0, 0, 1], port));
        // Redirect the selected portal to loopback so we can exercise port 443
        // without privileged listeners or contacting a real destination.
        let selected = tp_xrayconf::OutboundSpec {
            node_id: NodeId::new("loopback"),
            outbound: json!({"protocol":"freedom","settings":{"redirect":origin}}),
            sniffing: None,
            tcp_rules: if split {
                vec![TcpRule {
                    action: TcpAction::Direct,
                    matcher: TcpMatch::Domains(vec!["full:direct.test".into()]),
                }]
            } else {
                vec![]
            },
        };
        let config = tp_xrayconf::generate_tun(&tp_xrayconf::TunConfigInputs {
            dns: Default::default(),
            api_socket: dir.join(format!("api-{split}.sock")),
            selected,
            log_level: LogLevel::Info,
            addresses: vec!["198.18.0.1/15".into()],
            gateway: "198.18.0.1".into(),
            mtu: 1420,
            dns_server_addr: [127, 0, 0, 2].into(),
            dns_upstream: [127, 0, 0, 2].into(),
            physical_interface: "lo0".into(),
        })
        .unwrap();
        let mut config: serde_json::Value = serde_json::from_str(&config).unwrap();
        // Keep the tunnel tag and routing, substituting SOCKS for the utun descriptor.
        config["inbounds"][0] = json!({"tag":tp_xrayconf::TUN_TAG,"protocol":"socks",
            "listen":"127.0.0.1","port":port,"settings":{"udp":true}});
        let client = start_server(dir, config, &[port]).await;
        tokio::time::timeout(CONNECT_DEADLINE, async {
            udp_round_trip(socks, &udp).await;
            assert_eq!(
                socks5_get(socks, "127.0.0.1", 443, "/").await,
                expected_payload()
            );
            if split {
                let (_control, _client) = send_udp(socks, 443).await;
                assert!(
                    tokio::time::timeout(Duration::from_secs(1), udp.recv(&mut [0; 128]))
                        .await
                        .is_err(),
                    "UDP/443 reached the portal with split routing enabled"
                );
            } else {
                udp_round_trip_to(socks, &udp, 443).await;
            }
        })
        .await
        .unwrap();
        client.stop().await.unwrap();
    }
    http.abort();
}

async fn routing_request(socks: SocketAddr, origin: SocketAddr, host: &str) -> TcpStream {
    assert!(origin.ip().is_loopback());
    let mut socket = socks_session(socks).await;
    let mut request = vec![5, 1, 0];
    match origin {
        SocketAddr::V4(addr) => {
            request.push(1);
            request.extend_from_slice(&addr.ip().octets());
        }
        SocketAddr::V6(addr) => {
            request.push(4);
            request.extend_from_slice(&addr.ip().octets());
        }
    }
    request.extend_from_slice(&origin.port().to_be_bytes());
    socket.write_all(&request).await.unwrap();
    let mut reply = [0; 10];
    socket.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply[..4], &[5, 0, 0, 1]);
    socket
        .write_all(
            format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    socket
}

async fn routing_get(socks: SocketAddr, origin: SocketAddr, host: &str) -> String {
    let mut socket = routing_request(socks, origin, host).await;
    let mut response = String::new();
    tokio::time::timeout(Duration::from_secs(5), socket.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    response
}

async fn check_proxy_route(
    client: &tp_ipc::Client,
    host: &str,
    origin: RuleOrigin,
    expected: Route,
) {
    let check = Request::CheckDomain {
        domain: host.into(),
        mode: RunMode::Proxy,
    };
    let Response::DomainCheck { decision } = client.request(check).await.unwrap() else {
        panic!("expected a domain check")
    };
    assert_eq!(decision.origin, origin);
    assert_eq!(decision.route, Some(expected));
    if origin == RuleOrigin::Xray {
        assert_eq!(decision.matched, None);
    }
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn restoring_approved_rules_requires_an_idle_session() {
    let (feed, _) = start_subscription_server(tcp_profile(1, false).to_string());
    let url = format!("http://{feed}");
    let first = ControlHarness::start("restore-policy", None).await;
    add_subscription(&first.client, &url).await;
    let source = routing_sources(&first.client).await.pop().unwrap().source;
    first
        .client
        .request(Request::SetRoutingSource {
            source: Some(source),
        })
        .await
        .unwrap();
    let dir = first.restart_dir().await;
    let path = dir.join("subscriptions.json");
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, "[").unwrap();
    let (port, _, member) = controlled_member().await;
    std::fs::write(
        dir.join("subscription.txt"),
        tcp_profile(port, true).to_string(),
    )
    .unwrap();
    let (h, socks) = start_proxy(&dir, feed).await;
    let client = &h.client;
    let mut events = client.events();
    let node = list_nodes(client).await.pop().unwrap();
    assert_eq!(node.protocol, "balancer");
    client
        .request(Request::Connect {
            node_id: node.id,
            mode: RunMode::Proxy,
        })
        .await
        .unwrap();
    wait_for_stage(&mut events, Stage::Connected, CONNECT_DEADLINE).await;
    std::fs::write(&path, &saved).unwrap();
    let rejected = client
        .request(Request::AddSubscription { url: url.clone() })
        .await
        .unwrap_err();
    assert_eq!(rejected.code, ErrorCode::Conflict);
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert!(matches!(client.request(Request::GetRouting).await.unwrap(),
        Response::Routing { sources, unconfirmed: false, .. } if sources.is_empty()));
    let host = "blocked.direct.test";
    check_proxy_route(client, host, RuleOrigin::Default, Route::SelectedProxy).await;
    assert!(routing_get(socks, feed, host).await.ends_with("pool"));
    client.request(Request::Disconnect).await.unwrap();
    wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
    add_subscription(client, &url).await;
    check_proxy_route(client, host, RuleOrigin::Provider, Route::Block).await;
    h.shutdown().await;
    member.abort();
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn tcp_routing_edits_keep_the_group_process_and_open_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = listener.local_addr().unwrap();
    let (port, _, member) = controlled_member().await;
    let mut group = tcp_profile(port, true);
    // A missing balancer rule falls back to the first outbound, not the pool.
    let fallback = profile("Unused", UUID_1, free_port())["outbounds"][0].take();
    group["outbounds"]
        .as_array_mut()
        .unwrap()
        .insert(0, fallback);
    let (feed, _) = start_subscription_server(group.to_string());
    let (h, socks) = start_proxy(&temp_dir("hot-group"), origin).await;
    let client = &h.client;
    add_subscription(client, &format!("http://{feed}")).await;
    let node = list_nodes(client).await.pop().unwrap();
    assert_eq!(node.protocol, "balancer");
    let source = routing_sources(client).await.pop().unwrap().source;
    let mut events = client.events();
    client
        .request(Request::Connect {
            node_id: node.id.clone(),
            mode: RunMode::Proxy,
        })
        .await
        .unwrap();
    let connected = wait_for_stage(&mut events, Stage::Connected, CONNECT_DEADLINE).await;
    let pid = connected.datapath.pid.unwrap();
    let edit = async |request| {
        let response = client.request(request).await.unwrap();
        assert!(
            matches!(response, Response::Ok { warning: None }),
            "{response:?}"
        );
        let Response::Status(view) = client.request(Request::Status).await.unwrap() else {
            panic!("expected status")
        };
        assert_eq!(view.stage, Stage::Connected);
        assert_eq!(view.datapath.pid, Some(pid));
        assert_eq!(view.node_id.as_ref(), Some(&node.id));
    };
    let host = "blocked.direct.test";
    let get = || routing_get(socks, origin, host);
    assert!(get().await.ends_with("pool"));
    edit(Request::SetRoutingSource {
        source: Some(source),
    })
    .await;
    assert!(get().await.starts_with("HTTP/1.1 403"));

    // Confirm Xray opened the direct connection before changing the policy.
    let mut open = routing_request(socks, origin, "direct.test").await;
    let (mut peer, _) = tokio::time::timeout(CONNECT_DEADLINE, listener.accept())
        .await
        .unwrap()
        .unwrap();
    // A TestRoute RPC would advance the balancer. Groups use the confirmed rules instead.
    check_proxy_route(client, "direct.test", RuleOrigin::Provider, Route::Direct).await;
    let rule = LocalRule {
        kind: LocalKind::Exact,
        target: host.into(),
        route: Route::SelectedProxy,
    };
    edit(Request::AddLocalRule { rule: rule.clone() }).await;
    assert!(get().await.ends_with("pool"));
    check_proxy_route(client, host, RuleOrigin::Local, Route::SelectedProxy).await;
    edit(Request::RemoveLocalRules { rules: vec![rule] }).await;
    assert!(get().await.starts_with("HTTP/1.1 403"));
    check_proxy_route(client, host, RuleOrigin::Provider, Route::Block).await;
    edit(Request::SetRoutingSource { source: None }).await;
    assert!(get().await.ends_with("pool"));
    check_proxy_route(client, host, RuleOrigin::Default, Route::SelectedProxy).await;
    assert!(routing_get(socks, origin, "direct.test")
        .await
        .ends_with("pool"));
    peer.write_all(b"ok").await.unwrap();
    let mut reply = [0; 2];
    tokio::time::timeout(CONNECT_DEADLINE, open.read_exact(&mut reply))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&reply, b"ok");

    client.request(Request::Disconnect).await.unwrap();
    wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
    h.shutdown().await;
    member.abort();
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn tcp_routing_matches_ip_then_cidr_then_private_network() {
    let (origin, _) = start_subscription_server("direct".into());
    let (port, _, member) = controlled_member().await;
    let mut profile = tcp_profile(port, false);
    // A sniffed Host must not hide an IP exception. Without routeOnly all
    // three requests would hit the last portal rule instead.
    profile["inbounds"][0]["sniffing"]["routeOnly"] = json!(false);
    // Standalone builds need not ship the GeoIP database.
    let private = if xray_bin().ends_with("Contents/MacOS/xray") {
        "geoip:private"
    } else {
        "127.0.0.0/8"
    };
    profile["routing"]["rules"] = json!([
        {"ip":["127.0.0.1"], "outboundTag":"outside"},
        {"ip":["127.0.0.0/30"], "outboundTag":"pool-1"},
        {"ip":[private], "outboundTag":"reject"},
        {"domain":["full:origin.test"], "outboundTag":"pool-1"}
    ]);
    let (feed, _) = start_subscription_server(json!([profile]).to_string());
    let (h, socks) = start_proxy(&temp_dir("tcp-ip"), origin).await;
    let client = &h.client;
    add_subscription(client, &format!("http://{feed}")).await;
    let source = routing_sources(client).await.pop().unwrap().source;
    client
        .request(Request::SetRoutingSource {
            source: Some(source),
        })
        .await
        .unwrap();
    let mut events = client.events();
    client
        .request(Request::Connect {
            node_id: list_nodes(client).await.pop().unwrap().id,
            mode: RunMode::Proxy,
        })
        .await
        .unwrap();
    wait_for_stage(&mut events, Stage::Connected, CONNECT_DEADLINE).await;
    // Only the direct destination needs a listener. The portal answers CONNECT locally.
    let destination = |last| ([127, 0, 0, last], origin.port()).into();
    let get = |last| routing_get(socks, destination(last), "origin.test");
    assert!(get(1).await.ends_with("direct"));
    assert!(get(2).await.ends_with("pool"));
    assert!(get(4).await.starts_with("HTTP/1.1 403"));
    client.request(Request::Disconnect).await.unwrap();
    wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
    h.shutdown().await;
    member.abort();
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn tcp_routing_local_networks_and_geo_groups_work_with_provider_off() {
    let (origin, _) = start_subscription_server("direct".into());
    let (port, _, member) = controlled_member().await;
    let (feed, _) = start_subscription_server(tcp_profile(port, false).to_string());
    let (h, socks) = start_proxy(&temp_dir("local-geo"), origin).await;
    let client = &h.client;
    add_subscription(client, &format!("http://{feed}")).await;
    assert!(!routing_sources(client).await[0].selected);

    let add = async |kind, target: &str, route| {
        client
            .request(Request::AddLocalRule {
                rule: LocalRule {
                    kind,
                    target: target.into(),
                    route,
                },
            })
            .await
            .unwrap();
    };
    let bundled = xray_bin().ends_with("Contents/MacOS/xray");
    if bundled {
        add(LocalKind::Geoip, "private", Route::Block).await;
        add(LocalKind::Geosite, "google", Route::SelectedProxy).await;
        let check = Request::CheckDomain {
            domain: "www.google.com".into(),
            mode: RunMode::Proxy,
        };
        let Response::DomainCheck { decision } = client.request(check).await.unwrap() else {
            panic!("expected offline match")
        };
        assert_eq!(decision.origin, RuleOrigin::Local);
        assert_eq!(decision.route, Some(Route::SelectedProxy));
        assert_eq!(decision.matched.as_deref(), Some("geosite:google"));
        assert_eq!(decision.source, None);
    } else {
        // Standalone Xray need not ship either database.
        add(LocalKind::Cidr, "127.0.0.0/8", Route::Block).await;
    }
    add(LocalKind::Cidr, "127.0.0.0/30", Route::SelectedProxy).await;
    add(LocalKind::Ip, "127.0.0.1", Route::Direct).await;
    add(LocalKind::Cidr, "::/127", Route::Block).await;
    add(LocalKind::Ip, "::1", Route::SelectedProxy).await;

    let mut events = client.events();
    client
        .request(Request::Connect {
            node_id: list_nodes(client).await.pop().unwrap().id,
            mode: RunMode::Proxy,
        })
        .await
        .unwrap();
    wait_for_stage(&mut events, Stage::Connected, CONNECT_DEADLINE).await;
    let get = |last, host| routing_get(socks, ([127, 0, 0, last], origin.port()).into(), host);
    assert!(get(1, "origin.test").await.ends_with("direct"));
    assert!(get(2, "origin.test").await.ends_with("pool"));
    assert!(get(4, "origin.test").await.is_empty());
    if bundled {
        // Same loopback IP. Only the sniffed Host changes, so GeoSite must beat GeoIP.
        assert!(get(4, "www.google.com").await.ends_with("pool"));
    }
    let v6 = (std::net::Ipv6Addr::LOCALHOST, origin.port()).into();
    assert!(routing_get(socks, v6, "origin.test")
        .await
        .ends_with("pool"));
    client.request(Request::Disconnect).await.unwrap();
    wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
    h.shutdown().await;
    member.abort();
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn tcp_routing_reaches_direct_block_and_portal_through_switch() {
    let (origin, hits) = start_subscription_server("direct".into());
    let (port, _, member) = controlled_member().await;
    // The connected portals supply no policy. Only the independent provider
    // below can route these hosts, and its proxy is never used.
    let mut group = tcp_profile(port, true);
    let mut single = tcp_profile(port, false);
    single["routing"]["rules"] = json!([]);
    single["inbounds"][0]["sniffing"]["routeOnly"] = json!(false);
    group["routing"]["rules"].as_array_mut().unwrap().drain(..3);
    let (feed, _) = start_subscription_server(json!([single, group]).to_string());
    let (h, socks) = start_proxy(&temp_dir("tcp-routing"), origin).await;
    let get = |host| routing_get(socks, origin, host);
    let client = &h.client;
    add_subscription(client, &format!("http://{feed}")).await;
    let nodes = list_nodes(client).await;
    assert_eq!(nodes.len(), 2);
    let mut provider = tcp_profile(1, false);
    let bundled = xray_bin().ends_with("Contents/MacOS/xray");
    if bundled {
        provider["routing"]["rules"][1]["domain"] =
            json!(["full:blocked.direct.test", "geosite:google", "geosite:aws"]);
        provider["routing"]["rules"][2]["domain"] =
            json!(["domain:direct.test", "geosite:category-ru"]);
    }
    let (rules_feed, _) = start_subscription_server(json!([provider]).to_string());
    add_subscription(client, &format!("http://{rules_feed}")).await;
    let source = routing_sources(client).await.pop().unwrap().source;
    let mut events = client.events();
    client
        .request(Request::Connect {
            node_id: nodes[0].id.clone(),
            mode: RunMode::Proxy,
        })
        .await
        .unwrap();
    wait_for_stage(&mut events, Stage::Connected, CONNECT_DEADLINE).await;
    // Even before the first rule, sniffing must not replace the SOCKS destination with Host.
    let proxied = get("direct.test").await;
    assert!(proxied.ends_with("pool"));
    assert!(
        proxied.contains(&format!("X-Target: {origin}\r\n")),
        "{proxied}"
    );
    check_proxy_route(
        client,
        "direct.test",
        RuleOrigin::Xray,
        Route::SelectedProxy,
    )
    .await;
    client
        .request(Request::SetRoutingSource {
            source: Some(source),
        })
        .await
        .unwrap();
    check_proxy_route(client, "direct.test", RuleOrigin::Xray, Route::Direct).await;
    if bundled {
        // The offline matcher cannot decide GeoSite regexes. Only TestRoute sees these names.
        check_proxy_route(client, "a.awsdns-42.com", RuleOrigin::Xray, Route::Block).await;
        check_proxy_route(
            client,
            "a.awsdns-xx.com",
            RuleOrigin::Xray,
            Route::SelectedProxy,
        )
        .await;
    }
    for (domain, route) in [
        ("override.direct.test", Route::SelectedProxy),
        ("outside.test", Route::Direct),
    ] {
        client
            .request(Request::AddLocalRule {
                rule: LocalRule {
                    kind: LocalKind::Exact,
                    target: domain.into(),
                    route,
                },
            })
            .await
            .unwrap();
    }
    assert!(get("direct.test").await.ends_with("direct"));
    for node in nodes.iter().rev() {
        client
            .request(Request::SwitchNode {
                node_id: node.id.clone(),
                mode: RunMode::Proxy,
            })
            .await
            .unwrap();
        wait_for_state(
            &mut events,
            "switched",
            |view| view.stage == Stage::Connected && view.node_id.as_ref() == Some(&node.id),
            CONNECT_DEADLINE,
        )
        .await;
        assert!(get("sub.direct.test").await.ends_with("direct"));
        assert!(get("blocked.direct.test").await.starts_with("HTTP/1.1 403"));
        if bundled {
            // Sniff the Host only. SOCKS still targets the loopback origin.
            assert!(get("www.google.com").await.starts_with("HTTP/1.1 403"));
        }
        assert!(get("indirect.test").await.ends_with("pool"));
        assert!(get("override.direct.test").await.ends_with("pool"));
        assert!(get("outside.test").await.ends_with("direct"));
    }
    assert_eq!(hits.load(Ordering::SeqCst), 5);
    client.request(Request::Disconnect).await.unwrap();
    wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
    h.shutdown().await;
    member.abort();
}
