//! Exercise the real client, owner and child process with an isolated helper socket.
//! A socket pair stands in for utun. Closing the test end makes the child exit.

use std::fs::{File, TryLockError};
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream as Tunnel;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{oneshot, watch};
use tokio::time::{timeout, Instant};
use tp_contract::error::{ErrorBody, ErrorCode};
use tp_contract::model::{ConnectPhase, ConnectionView, NodeId, NodeSource, RunMode, Stage};
use tp_contract::protocol::{Event, Request, Response};
use tp_helperproto::{send_fd, Request as Call, Response as Reply, SessionRef};
use tp_ipc::Client;

use crate::helper::tests::{
    accept_status, daemon_config, read_request_frame, write_response_frame,
};
use crate::network::{update, Network, Path, Uplink};
use crate::{Daemon, DaemonConfig};

// A switch reopens the SOCKS listener. Keep its port outside the default
// ephemeral range so other loopback connections cannot take them mid-switch.
pub(super) fn socks_listen() -> String {
    use std::sync::atomic::{AtomicU16, Ordering};
    static NEXT: AtomicU16 = AtomicU16::new(0);
    for _ in 0..100 {
        let pair = (std::process::id() + u32::from(NEXT.fetch_add(1, Ordering::Relaxed))) % 5000;
        let port = 20000 + 2 * pair as u16;
        let addr = ("127.0.0.1", port);
        if std::net::TcpListener::bind(addr).is_ok() && std::net::UdpSocket::bind(addr).is_ok() {
            return format!("127.0.0.1:{port}");
        }
    }
    panic!("No free SOCKS port");
}

fn wifi() -> Uplink {
    Uplink {
        interface: "en0".into(),
        ipv4: Some(Path {
            router: [192, 0, 2, 1].into(),
            addresses: [[192, 0, 2, 2].into()].into(),
        }),
        ipv6: None,
    }
}

fn dual_stack() -> Uplink {
    let mut dual = wifi();
    dual.ipv6 = Some(Path {
        router: "fe80::1".parse().unwrap(),
        addresses: ["2001:db8::2".parse().unwrap()].into(),
    });
    dual
}

fn ethernet() -> Uplink {
    Uplink {
        interface: "en1".into(),
        ..wifi()
    }
}

const DEADLINE: Duration = Duration::from_secs(8);

struct Fixture {
    shared: std::sync::Weak<crate::Shared>,
    config: DaemonConfig,
    listener: UnixListener,
    network: watch::Sender<Option<Uplink>>,
    client: Client,
    initial: tp_ipc::Replies,
    nodes: Vec<NodeId>,
    view: watch::Receiver<ConnectionView>,
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<(), ErrorBody>>,
}

impl Fixture {
    async fn start(tag: &str) -> Self {
        Self::start_at(tag, "127.0.0.1").await
    }

    async fn start_at(tag: &str, host: &str) -> Self {
        Self::start_with(tag, host, false).await
    }

    async fn start_with(tag: &str, host: &str, kill_switch: bool) -> Self {
        let mut config = daemon_config(tag);
        let socket = config.state_dir.join("h");
        config.xray_bin = config.state_dir.join("fake-xray");
        config.probe_url = "http://127.0.0.1:1/".into();
        std::fs::write(
            &config.subscription_file,
            format!("trojan://test@{host}:443#first\ntrojan://test@127.0.0.1:444#second"),
        )
        .unwrap();
        std::fs::write(
            &config.xray_bin,
            r#"#!/bin/sh
if [ "$1" = version ]; then echo fake-xray; exit 0; fi
if [ "$1" = api ]; then
    cat > "$0.routing"
    if test -f "$0.stall"; then exec sleep 15; fi
    test ! -f "$0.reject"
    exit $?
fi
if [ "$5" = stdin: ]; then cat > probe-input.json; exit 1; fi
exec python3 -c '
import json, os, socket, sys
api = json.load(open(sys.argv[1]))["api"]
s = socket.socket(socket.AF_UNIX)
s.bind(api["listen"])
s.listen()
os.read(int(os.environ["XRAY_TUN_FD"]), 1)
sys.exit(1)
' "$3"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&config.xray_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        tp_settings::save(
            &config.settings_path(),
            &tp_settings::Settings {
                kill_switch,
                socks_listen: socks_listen(),
                ..Default::default()
            },
        )
        .unwrap();
        let mut daemon = Daemon::bootstrap_with_helper(config.clone(), &socket)
            .await
            .unwrap();
        let app = config.state_dir.join("Synthetic.app");
        std::fs::create_dir(&app).unwrap();
        let exe = app.join("Contents/Resources/tp-daemon");
        std::sync::Arc::get_mut(&mut daemon.shared).unwrap().bundle =
            tp_helperproto::AppBundle::for_executable(&exe).unwrap();
        let shared = std::sync::Arc::downgrade(&daemon.shared);
        let view = daemon.shared.bus.watch_connection();
        let nodes = daemon
            .shared
            .catalog
            .lock()
            .await
            .unique_nodes()
            .map(|n| n.id.clone())
            .collect::<Vec<_>>();
        let listener = UnixListener::bind(&socket).unwrap();
        let bound = daemon.bind().await.unwrap();
        let (stop, stopping) = oneshot::channel();
        let (network, mut rx) = watch::channel(Some(wifi()));
        rx.mark_changed();
        let task =
            tokio::spawn(bound.serve_with_network(stopping, move || Network::new(rx.clone())));
        let client = Client::connect(&config.socket_path, "test").await.unwrap();
        let request = Request::Connect {
            node_id: nodes[0].clone(),
            mode: RunMode::Tun,
        };
        let initial = client.submit(request).await.unwrap();
        Self {
            shared,
            config,
            listener,
            network,
            client,
            initial,
            nodes,
            view,
            stop,
            task,
        }
    }

    async fn recovery(tag: &str, test: impl AsyncFnOnce(&mut Self, &SessionRef, Tunnel)) {
        timeout(Duration::from_secs(15), async {
            let mut f = Self::start(tag).await;
            let old = session("old");
            let child = f.connect(&old).await;
            test(&mut f, &old, child).await;
            f.finish().await;
        })
        .await
        .unwrap();
    }

    async fn offline(&mut self) -> ConnectionView {
        update(&self.network, None);
        self.wait_for(Stage::WaitingForNetwork).await
    }

    async fn release(&self, session: &SessionRef) {
        write_response_frame(&mut self.down(session, false).await, &Reply::Ok).await;
    }

    async fn expect_no_setup(&self) {
        assert!(timeout(Duration::from_millis(1200), self.listener.accept())
            .await
            .is_err());
    }

    async fn switch(&self, node: &NodeId) -> tp_ipc::Replies {
        let switch = Request::SwitchNode {
            mode: RunMode::Tun,
            node_id: node.clone(),
        };
        self.client.submit(switch).await.unwrap()
    }

    async fn reject_route(&self, reply: Reply) {
        let mut helper = accept_status(&self.listener, None).await;
        assert_eq!(
            read_request_frame(&mut helper).await,
            Call::DiscoverPhysical
        );
        write_response_frame(&mut helper, &reply).await;
        assert_eq!(helper.read(&mut [0]).await.unwrap(), 0, "unexpected TunUp");
    }

    fn recorded(&self) -> bool {
        self.config.state_dir.join("tun-session.json").exists()
    }

    async fn status(&self) -> ConnectionView {
        let Response::Status(view) = self.client.request(Request::Status).await.unwrap() else {
            panic!("expected status")
        };
        view
    }

    async fn wait_for(&mut self, stage: Stage) -> ConnectionView {
        self.view
            .wait_for(|v| v.stage == stage)
            .await
            .unwrap()
            .clone()
    }

    async fn prepare(&self, session: &SessionRef) -> (UnixStream, Tunnel) {
        let mut stream = accept_status(&self.listener, None).await;
        assert_eq!(
            read_request_frame(&mut stream).await,
            Call::DiscoverPhysical
        );
        let uplink = self.network.borrow().clone().unwrap();
        write_response_frame(&mut stream, &Reply::PhysicalUplink(uplink.routers())).await;
        let Call::TunUp {
            args,
            owner: previous,
        } = read_request_frame(&mut stream).await
        else {
            panic!("expected TunUp")
        };
        assert_eq!(args.physical, uplink.routers());
        assert_eq!(args.dns_servers.len(), 1);
        let server = &args.dns_servers[0];
        let (dns_route, upstream) = if uplink.ipv4.is_some() {
            (format!("{server}/32"), format!("tcp://{server}:53"))
        } else {
            assert_eq!(server, "2606:4700:4700::1111");
            (format!("{server}/128"), "tcp://1.1.1.1:53".into())
        };
        assert!(!args.bypass_routes.contains(&dns_route));
        assert_eq!(
            args.default_routes,
            ["0.0.0.0/1", "128.0.0.0/1", "::/1", "8000::/1", &dns_route]
        );
        assert_eq!(
            args.addresses,
            ["198.18.0.1/15", "fd65:6c65:706f:7274::1/128"]
        );
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(self.config.active_config_path()).unwrap())
                .unwrap();
        assert_eq!(
            config["inbounds"][0]["settings"]["dns"],
            serde_json::json!(args.dns_servers)
        );
        assert_eq!(config["dns"]["servers"], serde_json::json!([upstream]));
        if uplink.ipv4.is_none() {
            let handler = config["outbounds"]
                .as_array()
                .unwrap()
                .iter()
                .find(|o| o["protocol"] == "dns")
                .unwrap();
            assert_eq!(handler["settings"]["rewriteAddress"], "1.1.1.1");
        }
        assert_eq!(
            config["inbounds"][0]["settings"]["gateway"],
            serde_json::json!(args.addresses)
        );
        write_response_frame(
            &mut stream,
            &Reply::TunUp {
                session: session.clone(),
            },
        )
        .await;
        assert_eq!(
            read_request_frame(&mut stream).await,
            Call::TakeTunFd {
                session: session.clone()
            }
        );
        write_response_frame(
            &mut stream,
            &Reply::TakeTunFd {
                session: session.clone(),
            },
        )
        .await;
        let (control, fd) = Tunnel::pair().unwrap();
        send_fd(stream.as_fd(), fd.as_fd()).unwrap();
        if self.status().await.kill_switch != tp_contract::model::KillSwitch::Off {
            let Call::Protect {
                session: protected,
                owner,
                peers,
            } = read_request_frame(&mut stream).await
            else {
                panic!("missing protection before commit")
            };
            assert_eq!(protected, *session);
            if let Some(id) = previous {
                assert_eq!(id, owner);
            }
            assert!(
                !peers.is_empty()
                    && peers.iter().all(|p| p.address.ip().is_loopback()
                        && p.transport == tp_contract::model::PeerTransport::Tcp)
            );
            write_response_frame(&mut stream, &Reply::Ok).await;
        }
        assert_eq!(
            read_request_frame(&mut stream).await,
            Call::CommitRoutes {
                session: session.clone()
            }
        );
        let view = self.status().await;
        if view.stage != Stage::Reconnecting {
            assert_eq!(view.phase, Some(ConnectPhase::CommittingRoutes));
        }
        (stream, control)
    }

    async fn connect(&mut self, session: &SessionRef) -> Tunnel {
        let (mut stream, control) = self.prepare(session).await;
        write_response_frame(&mut stream, &Reply::Ok).await;
        let view = self.wait_for(Stage::Connected).await;
        assert_eq!(view.mode, Some(RunMode::Tun));
        control
    }

    async fn down(&self, session: &SessionRef, restarted: bool) -> UnixStream {
        let active = (!restarted).then_some(session);
        let mut stream = accept_status(&self.listener, active).await;
        assert_eq!(
            read_request_frame(&mut stream).await,
            Call::TunDown {
                session: session.clone()
            }
        );
        assert!(self.recorded());
        stream
    }

    async fn disconnect(&mut self, owned: &SessionRef) {
        self.client.request(Request::Disconnect).await.unwrap();
        self.release(owned).await;
        assert!(self
            .wait_for(Stage::Disconnected)
            .await
            .last_error
            .is_none());
    }

    async fn finish(self) {
        assert!(!self.recorded());
        self.stop.send(()).unwrap();
        self.task.await.unwrap().unwrap();
        std::fs::remove_dir_all(self.config.state_dir).unwrap();
    }
}

fn session(id: &str) -> SessionRef {
    SessionRef {
        id: id.into(),
        interface: "utun-test".into(),
    }
}

fn failed_dns() -> Reply {
    Reply::Error {
        error: ErrorBody::new(ErrorCode::Io, "DNS restore failed"),
    }
}

fn assert_update_blocked(updater: &File) {
    assert!(matches!(updater.try_lock(), Err(TryLockError::WouldBlock)));
}

// A concurrent child spawn can inherit the descriptor briefly before exec.
// Each caller bounds this wait with the test deadline.
async fn acquire_update(updater: &File) {
    loop {
        match updater.try_lock() {
            Ok(()) => return,
            Err(TryLockError::WouldBlock) => tokio::task::yield_now().await,
            Err(TryLockError::Error(error)) => panic!("{error}"),
        }
    }
}

#[tokio::test]
async fn bundle_update_excludes_connect_and_waits_for_network_recovery_to_stop() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start("bundle").await;
        let app = f.config.state_dir.join("Synthetic.app");
        let updater = File::open(&app).unwrap();
        assert_update_blocked(&updater); // Connect accepted, still preparing the TUN.
        let owned = session("old");
        let _child = f.connect(&owned).await;
        assert_update_blocked(&updater);
        f.offline().await;
        f.release(&owned).await;
        while f.recorded() {
            tokio::task::yield_now().await;
        }
        assert_eq!(f.status().await.stage, Stage::WaitingForNetwork);
        assert_update_blocked(&updater);
        let mut disconnect = f.client.submit(Request::Disconnect).await.unwrap();
        disconnect.next_reply().await.unwrap();
        acquire_update(&updater).await;
        let expect_conflict = async |mode, node: &NodeId| {
            let request = Request::Connect {
                node_id: node.clone(),
                mode,
            };
            let error = f.client.request(request).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
        };
        expect_conflict(RunMode::Tun, &f.nodes[1]).await;
        expect_conflict(RunMode::Proxy, &f.nodes[1]).await;
        assert_eq!(
            tp_settings::load(&f.config.settings_path())
                .unwrap()
                .selected_node
                .as_ref(),
            Some(&f.nodes[0])
        );
        std::fs::rename(&app, f.config.state_dir.join("Previous.app")).unwrap();
        std::fs::create_dir(&app).unwrap();
        drop(updater);
        expect_conflict(RunMode::Proxy, &f.nodes[0]).await;
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn probe_another_portal_on_the_physical_uplink_while_connected() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start("probe-uplink").await;
        let owned = session("first");
        let _child = f.connect(&owned).await;
        let mut events = f.client.events();
        let other = f.nodes[1].clone();
        f.client
            .request(Request::ProbeNodes {
                node_ids: vec![other.clone()],
            })
            .await
            .unwrap();
        loop {
            if let Event::Probe { result } = events.recv().await.unwrap() {
                assert_eq!(result.node_id, other);
                break;
            }
        }
        let config: serde_json::Value = serde_json::from_slice(
            &std::fs::read(f.config.state_dir.join("probe-input.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            config["outbounds"][0]["streamSettings"]["sockopt"]["interface"],
            "en0"
        );
        assert_eq!(f.status().await.stage, Stage::Connected);
        f.client.request(Request::Disconnect).await.unwrap();
        write_response_frame(&mut f.down(&owned, false).await, &Reply::Ok).await;
        f.wait_for(Stage::Disconnected).await;
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tun_resolves_the_server_before_committing_dns() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start_at("server-dns", "localhost").await;
        let owned = session("first");
        let (mut stream, _child) = f.prepare(&owned).await;
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(f.config.active_config_path()).unwrap()).unwrap();
        write_response_frame(&mut stream, &Reply::Ok).await;
        f.wait_for(Stage::Connected).await;
        f.client.request(Request::Disconnect).await.unwrap();
        write_response_frame(&mut f.down(&owned, false).await, &Reply::Ok).await;
        f.wait_for(Stage::Disconnected).await;
        f.finish().await;

        let server = &config["outbounds"][0];
        assert_eq!(server["settings"]["servers"][0]["address"], "localhost");
        assert_eq!(
            server["streamSettings"]["sockopt"]["domainStrategy"],
            "ForceIP"
        );
        let ips = config["dns"]["hosts"]["full:localhost"].as_array().unwrap();
        assert!(!ips.is_empty());
        assert!(ips.iter().all(|ip| ip
            .as_str()
            .unwrap()
            .parse::<std::net::IpAddr>()
            .unwrap()
            .is_loopback()));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn failed_commit_waits_for_confirmed_teardown() {
    async fn fail_commit(f: &mut Fixture) {
        let owned = session("pending");
        let (stream, _child) = f.prepare(&owned).await;
        let mut events = f.client.events();
        drop(stream); // The helper may have applied routes before losing the reply.
        for reply in [failed_dns(), Reply::Ok] {
            let mut cleanup = f.down(&owned, false).await;
            assert_eq!(f.status().await.stage, Stage::Disconnecting);
            write_response_frame(&mut cleanup, &reply).await;
        }
        let error = loop {
            match events.recv().await.unwrap() {
                Event::State { view } if view.stage == Stage::Disconnected => {
                    break view.last_error.unwrap()
                }
                Event::Notice { .. } => panic!("failure notice preceded the detailed state"),
                _ => {}
            }
        };
        assert_eq!(error.code, ErrorCode::Io);
        assert!(error.message.contains("peer closed"), "{error}");
    }

    timeout(DEADLINE, async {
        let mut f = Fixture::start("commit").await;
        fail_commit(&mut f).await;
        assert_eq!(
            f.initial.next_reply().await.unwrap_err(),
            f.status().await.last_error.unwrap()
        );
        f.finish().await;
    })
    .await
    .unwrap();

    Fixture::recovery("recovery-commit", async |f, old, _child| {
        update(&f.network, Some(ethernet()));
        f.release(old).await;
        fail_commit(f).await;
    })
    .await;
}

#[tokio::test]
async fn core_exit_waits_for_tunnel_cleanup() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start("crash").await;
        let owned = session("first");
        drop(f.connect(&owned).await);
        let mut first = f.down(&owned, false).await;
        assert_eq!(f.status().await.stage, Stage::Disconnecting);
        write_response_frame(&mut first, &failed_dns()).await;
        let mut next = f.down(&owned, false).await;
        assert_eq!(f.status().await.stage, Stage::Disconnecting);
        write_response_frame(&mut next, &Reply::Ok).await;
        let error = f.wait_for(Stage::Disconnected).await.last_error.unwrap();
        assert_eq!(error.code, ErrorCode::CoreExitedEarly);
        let detail = error.detail.unwrap();
        assert_eq!(detail["exit_code"], 1);
        assert_eq!(detail["reason"], "connection_interrupted");
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn disconnect_after_helper_restart() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start("disconnect").await;
        let owned = session("first");
        let _child = f.connect(&owned).await;
        assert_eq!(
            f.client.request(Request::Disconnect).await.unwrap(),
            Response::Accepted
        );
        drop(f.down(&owned, false).await);
        let mut next = f.down(&owned, true).await;
        assert_eq!(f.status().await.stage, Stage::Disconnecting);
        write_response_frame(&mut next, &Reply::Ok).await;
        assert!(f.wait_for(Stage::Disconnected).await.last_error.is_none());
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn incompatible_tunnel_target_preserves_active_and_recovering_sessions() {
    use serde_json::json;
    async fn assert_rejected(f: &Fixture, request: Request, code: ErrorCode) {
        let before = f.status().await;
        assert_eq!(f.client.request(request).await.unwrap_err().code, code);
        assert_eq!(f.status().await, before);
        assert_eq!(
            tp_settings::load(&f.config.settings_path())
                .unwrap()
                .selected_node
                .as_ref(),
            Some(&f.nodes[0])
        );
    }

    Fixture::recovery("reject-switch", async |f, old, _tunnel| {
        let member = |tag: &str, address: &str| {
            json!({"tag":tag, "protocol":"trojan",
            "settings":{"servers":[{"address":address,"port":445,"password":"test"}]}})
        };
        let group = json!({
            "outbounds":[member("pool-1","1.1.1.1"), member("pool-2","1.0.0.1")],
            "routing":{"balancers":[{"tag":"auto","selector":["pool-"]}],
                "rules":[{"network":"tcp,udp","balancerTag":"auto"}]}
        });
        let mut invalid = member("invalid", "portal.test");
        invalid["streamSettings"] = json!({"sockopt":{"addressPortStrategy":"TxtPortOnly"}});
        let mut xdrive = member("storage", "storage.test");
        xdrive["streamSettings"] = json!({"network":"xdrive"});
        let payload = json!([group, {"outbounds":[invalid]}, {"outbounds":[xdrive]}]).to_string();
        let Response::NodesImported { ids, .. } = f
            .client
            .request(Request::ImportNodes { payload })
            .await
            .unwrap()
        else {
            panic!("expected imported portals")
        };
        assert_eq!(ids.len(), 3);
        assert_rejected(
            f,
            Request::SwitchNode {
                mode: RunMode::Tun,
                node_id: ids[2].clone(),
            },
            ErrorCode::InvalidRequest,
        )
        .await;
        let collision = Request::SwitchNode {
            mode: RunMode::Tun,
            node_id: ids[0].clone(),
        };
        assert_rejected(f, collision, ErrorCode::Conflict).await;
        let node_id = ids[1].clone();
        let switch = Request::SwitchNode {
            mode: RunMode::Tun,
            node_id: node_id.clone(),
        };
        assert_rejected(f, switch.clone(), ErrorCode::InvalidRequest).await;
        let proxy_switch = Request::SwitchNode {
            mode: RunMode::Proxy,
            node_id: f.nodes[1].clone(),
        };
        assert_rejected(f, proxy_switch.clone(), ErrorCode::Conflict).await;
        f.offline().await;
        assert_rejected(f, proxy_switch, ErrorCode::Conflict).await;
        assert_rejected(f, switch, ErrorCode::InvalidRequest).await;
        f.disconnect(old).await;
        assert_rejected(
            f,
            Request::Connect {
                node_id,
                mode: RunMode::Tun,
            },
            ErrorCode::InvalidRequest,
        )
        .await;
    })
    .await;
}

#[tokio::test]
async fn switch_waits_for_teardown_and_preserves_mode() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start_at("switch", "1.1.1.1").await;
        let first = session("first");
        let second = session("second");
        let _old = f.connect(&first).await;
        let target = f.nodes[1].clone();
        let observer = Client::connect(&f.config.socket_path, "observer")
            .await
            .unwrap();
        let mut events = observer.events();
        let mut switched = f.switch(&target).await;
        let mut down = f.down(&first, false).await;
        assert_eq!(f.status().await.stage, Stage::Disconnecting);
        write_response_frame(&mut down, &Reply::Ok).await;
        let _new = f.connect(&second).await;
        assert_eq!(
            switched.next_reply().await.unwrap(),
            Response::Status(f.status().await)
        );
        // A watch receiver can coalesce transitions. Check the actual IPC event stream.
        for stage in [Stage::Disconnecting, Stage::Connecting] {
            loop {
                if let Event::State { view } = events.recv().await.unwrap() {
                    assert_eq!(view.stage, stage);
                    break;
                }
            }
        }
        observer.close().await;
        assert_eq!(f.status().await.node_id, Some(target));
        f.client.request(Request::Disconnect).await.unwrap();
        write_response_frame(&mut f.down(&second, false).await, &Reply::Ok).await;
        f.wait_for(Stage::Disconnected).await;
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn sign_in_during_manual_switch_defers_the_replacement() {
    Fixture::recovery("switch-login", async |f, old, _child| {
        let target = f.nodes[1].clone();
        let mut switched = f.switch(&target).await;
        let mut down = f.down(old, false).await;
        update(&f.network, None);
        write_response_frame(&mut down, &Reply::Ok).await;

        f.expect_no_setup().await;
        let Response::Status(waiting) = switched.next_reply().await.unwrap() else {
            panic!("expected pending switch")
        };
        assert_eq!(waiting.stage, Stage::WaitingForNetwork);
        assert_eq!(waiting.node_id.as_ref(), Some(&target));

        update(&f.network, Some(ethernet()));
        let new = session("replacement");
        let _new = f.connect(&new).await;
        assert_eq!(f.status().await.node_id, Some(target));
        f.disconnect(&new).await;
    })
    .await;
}

#[tokio::test]
async fn sign_in_during_commit_cancels_a_superseded_switch() {
    Fixture::recovery("superseded", async |f, old, _child| {
        let mut switched = f.switch(&f.nodes[1]).await;
        f.release(old).await;
        let interrupted = session("interrupted");
        let (_commit, _replacement) = f.prepare(&interrupted).await;
        f.offline().await;
        let mut cleanup = f.down(&interrupted, false).await;
        f.switch(&f.nodes[0]).await.next_reply().await.unwrap();
        write_response_frame(&mut cleanup, &Reply::Ok).await;
        assert_eq!(
            switched.next_reply().await.unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(f.status().await.node_id, Some(f.nodes[0].clone()));
        f.client.request(Request::Disconnect).await.unwrap();
        f.wait_for(Stage::Disconnected).await;
        update(&f.network, Some(wifi()));
        f.expect_no_setup().await;
    })
    .await;
}

#[tokio::test]
async fn disconnect_during_switch_teardown_cancels_the_replacement() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start("cancel").await;
        let owned = session("first");
        let _old = f.connect(&owned).await;
        let mut switched = f.switch(&f.nodes[1]).await;
        let mut down = f.down(&owned, false).await;
        let other = Client::connect_with_topics(&f.config.socket_path, "cancel", &[]).await.unwrap();
        let mut stopped = other.submit(Request::Disconnect).await.unwrap();
        assert_eq!(f.status().await.stage, Stage::Disconnecting);
        assert!(timeout(Duration::from_millis(50), stopped.next_reply()).await.is_err());
        write_response_frame(&mut down, &Reply::Ok).await;
        assert_eq!(switched.next_reply().await.unwrap_err().code, ErrorCode::Conflict);
        assert!(matches!(stopped.next_reply().await.unwrap(), Response::Status(view) if view.stage == Stage::Disconnected));

        // A second helper connection would mean it started setting up the replacement.
        tokio::select! {
            biased;
            _ = f.listener.accept() => panic!("started a replacement after disconnect"),
            view = f.view.wait_for(|v| v.stage == Stage::Disconnected) => {
                assert!(view.unwrap().last_error.is_none());
            }
        }
        assert_eq!(f.status().await.stage, Stage::Disconnected);
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn disconnect_interrupts_route_commit_and_rejected_connect_preserves_selection() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start("busy").await;
        let owned = session("first");
        let (_unanswered, _child) = f.prepare(&owned).await;
        let other = Request::Connect {
            node_id: f.nodes[1].clone(),
            mode: RunMode::Tun,
        };
        assert_eq!(
            f.client.request(other).await.unwrap_err().code,
            ErrorCode::Conflict
        );
        let Response::Settings(settings) = f.client.request(Request::GetSettings).await.unwrap()
        else {
            panic!("expected settings")
        };
        assert_eq!(settings.selected_node.as_ref(), Some(&f.nodes[0]));
        assert_eq!(
            f.client.request(Request::Disconnect).await.unwrap(),
            Response::Accepted
        );
        // No commit reply arrives. The owner must still close the core and restore networking.
        write_response_frame(&mut f.down(&owned, false).await, &Reply::Ok).await;
        f.wait_for(Stage::Disconnected).await;
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn shutdown_during_route_commit_reaps_core_before_cleanup() {
    timeout(DEADLINE, async {
        let f = Fixture::start("pending").await;
        let owned = session("first");
        let (_unanswered, control) = f.prepare(&owned).await;
        let pid = f.status().await.datapath.pid.unwrap();
        let updater = File::open(f.config.state_dir.join("Synthetic.app")).unwrap();
        f.stop.send(()).unwrap();

        let mut cleanup = accept_status(&f.listener, Some(&owned)).await;
        assert_eq!(
            read_request_frame(&mut cleanup).await,
            Call::TunDown { session: owned }
        );
        assert_update_blocked(&updater);
        // Check the child at the cleanup boundary. Socket EOF can arrive later.
        // SAFETY: signal zero only checks whether the fixture's process still exists.
        assert_eq!(unsafe { libc::kill(pid as libc::pid_t, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
        control.set_nonblocking(true).unwrap();
        let mut control = UnixStream::from_std(control).unwrap();
        assert_eq!(control.read(&mut [0]).await.unwrap(), 0);
        write_response_frame(&mut cleanup, &Reply::Ok).await;
        f.task.await.unwrap().unwrap();
        acquire_update(&updater).await;
        assert!(!f.config.state_dir.join("tun-session.json").exists());
        std::fs::remove_dir_all(f.config.state_dir).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn restart_finishes_failed_shutdown() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start("shutdown").await;
        let owned = session("first");
        let _child = f.connect(&owned).await;
        f.client.request(Request::Disconnect).await.unwrap();
        let interrupted = f.down(&owned, false).await;
        f.stop.send(()).unwrap();
        drop(interrupted);
        let socket = f.config.state_dir.join("h");
        let mut last = accept_status(&f.listener, Some(&owned)).await;
        let down = Call::TunDown {
            session: owned.clone(),
        };
        assert_eq!(read_request_frame(&mut last).await, down);
        assert!(
            matches!(Daemon::bootstrap_with_helper(f.config.clone(), &socket).await,
            Err(error) if error.code == ErrorCode::Conflict)
        );
        write_response_frame(&mut last, &failed_dns()).await;
        let error = f.task.await.unwrap().unwrap_err();
        assert_eq!(error.message, "DNS restore failed");
        let recovery = async {
            let mut next = accept_status(&f.listener, Some(&owned)).await;
            assert_eq!(read_request_frame(&mut next).await, down);
            write_response_frame(&mut next, &Reply::Ok).await;
        };
        let (result, ()) = tokio::join!(
            Daemon::bootstrap_with_helper(f.config.clone(), &socket),
            recovery
        );
        let restarted = result.unwrap();
        assert_eq!(restarted.shared.bus.connection().stage, Stage::Disconnected);
        assert!(!f.config.state_dir.join("tun-session.json").exists());
        std::fs::remove_dir_all(f.config.state_dir).unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn cannot_delete_a_switch_target_or_active_portal() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start("active-delete").await;
        let first = session("first");
        let second = session("second");
        let _old = f.connect(&first).await;
        f.client
            .request(Request::ImportNodes {
                payload: "trojan://fake@127.0.0.1:445#manual".into(),
            })
            .await
            .unwrap();
        let Response::Nodes { nodes } = f
            .client
            .request(Request::ListNodes {
                source: Some(NodeSource::Manual),
            })
            .await
            .unwrap()
        else {
            panic!()
        };
        let node_id = nodes
            .into_iter()
            .find(|node| node.name == "manual")
            .unwrap()
            .id;
        let delete = Request::DeleteNode {
            node_id: node_id.clone(),
        };
        f.client
            .request(Request::SwitchNode {
                mode: RunMode::Tun,
                node_id,
            })
            .await
            .unwrap();
        let mut down = f.down(&first, false).await;
        assert_eq!(
            f.client.request(delete.clone()).await.unwrap_err().code,
            ErrorCode::Conflict
        );
        write_response_frame(&mut down, &Reply::Ok).await;
        let _new = f.connect(&second).await;
        assert_eq!(
            f.client.request(delete.clone()).await.unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(f.status().await.stage, Stage::Connected);
        f.client.request(Request::Disconnect).await.unwrap();
        write_response_frame(&mut f.down(&second, false).await, &Reply::Ok).await;
        f.wait_for(Stage::Disconnected).await;
        assert_eq!(
            f.client.request(delete).await.unwrap(),
            Response::Ok { warning: None }
        );
        f.finish().await;
    })
    .await
    .unwrap();
}

#[test]
fn only_a_changed_uplink_advances_the_network_revision() {
    let (tx, rx) = watch::channel(Some(wifi()));
    update(&tx, Some(wifi()));
    assert!(!rx.has_changed().unwrap());
    let mut changed = wifi();
    changed.ipv4.as_mut().unwrap().addresses = [[192, 0, 2, 4].into()].into();
    update(&tx, Some(changed));
    assert!(rx.has_changed().unwrap());
}

#[test]
fn ipv6_router_change_advances_the_revision_with_unchanged_ipv4() {
    let mut dual = dual_stack();
    let (tx, rx) = watch::channel(Some(dual.clone()));
    dual.ipv6.as_mut().unwrap().router = "fe80::2".parse().unwrap();
    update(&tx, Some(dual));
    assert!(rx.has_changed().unwrap());
}

#[test]
fn continuous_changes_cannot_delay_recovery_beyond_four_seconds() {
    let mut recovery = super::Recovery::new(NodeId::new("test"), Network::default());
    let start = Instant::now();
    for millis in [0, 750, 1500, 2250, 3000, 3750] {
        recovery.schedule(true, start + Duration::from_millis(millis));
    }
    assert_eq!(recovery.ready, Some(start + Duration::from_secs(4)));
    recovery.schedule(false, start + Duration::from_secs(4));
    assert_eq!(recovery.ready, None);
    recovery.schedule(true, start + Duration::from_secs(5));
    assert_eq!(recovery.ready, Some(start + Duration::from_secs(6)));
}

#[tokio::test]
async fn brief_outage_during_startup_recovers_once_on_the_same_network() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start("brief-loss").await;
        let old = session("old");
        let new = session("new");
        let (mut commit, _old) = f.prepare(&old).await;
        let before = f.status().await;
        update(&f.network, None);
        update(&f.network, Some(wifi()));
        write_response_frame(&mut commit, &Reply::Ok).await;
        let mut down = f.down(&old, false).await;
        assert_eq!(f.status().await.stage, Stage::Reconnecting);
        write_response_frame(&mut down, &Reply::Ok).await;
        let _new = f.connect(&new).await;
        let after = f.status().await;
        assert_eq!(after.node_id, before.node_id);
        assert_ne!(after.datapath.pid, before.datapath.pid);
        update(&f.network, Some(wifi()));
        f.expect_no_setup().await;
        f.disconnect(&new).await;
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn disconnect_cancels_recovery_even_while_the_catalog_is_locked() {
    Fixture::recovery("locked-cancel", async |f, old, _tunnel| {
        let shared = f.shared.upgrade().unwrap();
        let _catalog = shared.catalog.lock().await;
        update(&f.network, Some(ethernet()));
        f.release(old).await;
        while f.recorded() {
            tokio::task::yield_now().await;
        }
        let reader = Client::connect(&f.config.socket_path, "routing")
            .await
            .unwrap();
        for read in [
            Request::GetRouting,
            Request::CheckDomain {
                domain: "test.example".into(),
                mode: RunMode::Tun,
            },
        ] {
            let error = timeout(Duration::from_secs(1), reader.request(read))
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(error.detail.unwrap()["reason"], "routing_busy");
        }
        let mut stop = f.client.submit(Request::Disconnect).await.unwrap();
        timeout(Duration::from_secs(2), stop.next_reply())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(f.status().await.stage, Stage::Disconnected);
    })
    .await;
}

#[tokio::test]
async fn routing_contention_cannot_delay_disconnect_or_partially_save_an_edit() {
    Fixture::recovery("locked-routing", async |f, old, _tunnel| {
        let shared = f.shared.upgrade().unwrap();
        let catalog = shared.catalog.lock().await;
        let reader = Client::connect(&f.config.socket_path, "routing")
            .await
            .unwrap();
        let check = Request::CheckDomain {
            domain: "name.test".into(),
            mode: RunMode::Proxy,
        };
        let error = reader.request(check.clone()).await.unwrap_err();
        assert_eq!(error.detail.unwrap()["reason"], "routing_busy");
        let add = Request::AddLocalRule {
            rule: tp_contract::model::LocalRule {
                kind: tp_contract::model::LocalKind::Exact,
                target: "name.test".into(),
                route: tp_contract::model::Route::Block,
            },
        };
        let error = reader.request(add).await.unwrap_err();
        assert_eq!(error.detail.unwrap()["reason"], "routing_busy");
        assert!(tp_settings::load(&f.config.settings_path())
            .unwrap()
            .local_rules
            .is_empty());
        drop(catalog);
        let _settings = shared.settings.lock().await;
        let error = reader.request(check).await.unwrap_err();
        assert_eq!(error.detail.unwrap()["reason"], "routing_busy");
        let error = reader.request(Request::GetRouting).await.unwrap_err();
        assert_eq!(error.detail.unwrap()["reason"], "routing_busy");
        timeout(Duration::from_secs(2), f.disconnect(old))
            .await
            .unwrap();
    })
    .await;
}

#[tokio::test]
async fn a_pending_prediction_cannot_deadlock_a_switch_after_an_import() {
    Fixture::recovery("locked-check", async |f, old, _tunnel| {
        let shared = f.shared.upgrade().unwrap();
        let catalog = shared.catalog.lock().await;
        let reader = Client::connect(&f.config.socket_path, "routing")
            .await
            .unwrap();
        let check = reader.request(Request::CheckDomain {
            domain: "name.test".into(),
            mode: RunMode::Proxy,
        });
        // Let the prediction run first. A switch on a second connection
        // needs the same catalog before the session owner can accept it.
        let switch = async {
            tokio::time::sleep(Duration::from_millis(25)).await;
            f.switch(&f.nodes[1]).await
        };
        let finish_import = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(catalog);
        };
        let (result, mut switched, ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(check, switch, finish_import)
        })
        .await
        .expect("switch stalled after the import released the catalog");
        assert_eq!(
            result.unwrap_err().detail.unwrap()["reason"],
            "routing_busy"
        );
        f.release(old).await;
        let new = session("replacement");
        let _new = f.connect(&new).await;
        switched.next_reply().await.unwrap();
        f.disconnect(&new).await;
    })
    .await;
}

#[tokio::test]
async fn network_loss_interrupts_a_switch_waiting_for_the_catalog() {
    Fixture::recovery("locked-offline", async |f, old, _tunnel| {
        let target = f.nodes[1].clone();
        let _switch = f.switch(&target).await;
        let shared = f.shared.upgrade().unwrap();
        let _catalog = shared.catalog.lock().await;
        f.release(old).await;
        f.wait_for(Stage::Connecting).await;
        update(&f.network, None);
        let offline = timeout(Duration::from_secs(2), f.wait_for(Stage::WaitingForNetwork))
            .await
            .unwrap();
        assert_eq!(offline.node_id, Some(target));
        f.client.request(Request::Disconnect).await.unwrap();
        f.wait_for(Stage::Disconnected).await;
    })
    .await;
}

#[tokio::test]
async fn recovery_switch_does_not_wait_behind_its_own_startup() {
    Fixture::recovery("locked-switch", async |f, old, _tunnel| {
        let shared = f.shared.upgrade().unwrap();
        let catalog = shared.catalog.lock().await;
        update(&f.network, Some(ethernet()));
        f.release(old).await;
        while f.recorded() {
            tokio::task::yield_now().await;
        }
        let target = f.nodes[1].clone();
        {
            let switching = f.switch(&target);
            tokio::pin!(switching);
            // The switch needs the same FIFO mutex as the suspended startup.
            assert!(timeout(Duration::from_millis(100), &mut switching)
                .await
                .is_err());
            drop(catalog);
            let mut reply = timeout(Duration::from_secs(2), switching).await.unwrap();
            reply.next_reply().await.unwrap();
        }
        let next = session("replacement");
        let _child = f.connect(&next).await;
        assert_eq!(f.status().await.node_id, Some(target));
        f.disconnect(&next).await;
    })
    .await;
}

#[tokio::test]
async fn offline_switch_waits_for_one_settled_path_and_uses_the_new_portal() {
    Fixture::recovery("offline-switch", async |f, old, _tunnel| {
        let new = session("new");

        let waiting = f.offline().await;
        assert_eq!(waiting.node_id, Some(f.nodes[0].clone()));
        let target = f.nodes[1].clone();
        for (index, node) in [&target, &f.nodes[0], &target].into_iter().enumerate() {
            let mut switched = f.switch(node).await;
            let Response::Status(selected) = switched.next_reply().await.unwrap() else {
                panic!("expected recovery target")
            };
            assert_eq!(selected.stage, Stage::WaitingForNetwork);
            assert_eq!(selected.node_id.as_ref(), Some(node));
            if index == 0 {
                f.release(old).await;
            }
            let view = f.status().await;
            assert_eq!(view.stage, Stage::WaitingForNetwork);
            assert_eq!(view.node_id.as_ref(), Some(node));
        }
        f.expect_no_setup().await;
        update(&f.network, Some(wifi()));
        f.wait_for(Stage::Reconnecting).await;
        update(&f.network, Some(ethernet()));
        let _new = f.connect(&new).await;
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(f.config.active_config_path()).unwrap()).unwrap();
        assert!(config["inbounds"]
            .as_array()
            .unwrap()
            .iter()
            .any(|inbound| inbound["settings"]["autoOutboundsInterface"] == "en1"));
        assert_eq!(f.status().await.node_id, Some(target));
        f.disconnect(&new).await;
    })
    .await;
}

#[tokio::test]
async fn disconnect_offline_prevents_revival() {
    Fixture::recovery("offline-stop", async |f, old, _tunnel| {
        f.offline().await;
        f.disconnect(old).await;
        update(&f.network, Some(wifi()));
        f.expect_no_setup().await;
        assert_eq!(f.status().await.stage, Stage::Disconnected);
    })
    .await;
}

#[tokio::test]
async fn cancelling_an_offline_switch_restores_manual_connection_progress() {
    Fixture::recovery("offline-cancel", async |f, old, _tunnel| {
        f.offline().await;
        f.switch(&f.nodes[1]).await;
        f.release(old).await;
        while f.recorded() {
            tokio::task::yield_now().await;
        }
        assert_eq!(f.status().await.stage, Stage::WaitingForNetwork);
        f.client.request(Request::Disconnect).await.unwrap();
        assert!(f.wait_for(Stage::Disconnected).await.last_error.is_none());

        update(&f.network, Some(wifi()));
        let request = Request::Connect {
            node_id: f.nodes[0].clone(),
            mode: RunMode::Tun,
        };
        assert_eq!(f.client.request(request).await.unwrap(), Response::Accepted);
        f.wait_for(Stage::Connecting).await;
        let manual = session("manual");
        let _child = f.connect(&manual).await;
        f.disconnect(&manual).await;
    })
    .await;
}

#[tokio::test]
async fn loss_during_commit_rolls_back_before_replacing_and_disconnect_wins() {
    Fixture::recovery("recovery-race", async |f, old, _tunnel| {
        let interrupted = session("interrupted");

        update(&f.network, Some(ethernet()));
        f.release(old).await;
        let (_pending, _child) = f.prepare(&interrupted).await;
        assert_eq!(f.status().await.stage, Stage::Reconnecting);
        update(&f.network, None);
        let mut cleanup = f.down(&interrupted, false).await;
        let target = f.nodes[1].clone();
        f.switch(&target).await;
        update(&f.network, Some(wifi()));
        f.client.request(Request::Disconnect).await.unwrap();
        assert_eq!(f.wait_for(Stage::Disconnecting).await.node_id, Some(target));
        write_response_frame(&mut cleanup, &Reply::Ok).await;
        assert!(f.wait_for(Stage::Disconnected).await.last_error.is_none());
    })
    .await;
}

#[tokio::test]
async fn route_discovery_retries_are_bounded_and_leave_the_actual_error() {
    Fixture::recovery("retry-route", async |f, old, _tunnel| {
        let mut changed = wifi();
        changed.ipv4.as_mut().unwrap().router = [192, 0, 2, 22].into();
        update(&f.network, Some(changed));
        f.release(old).await;
        // Same interface, but the kernel still has the previous gateway.
        f.reject_route(Reply::PhysicalUplink(wifi().routers()))
            .await;
        for _ in 0..2 {
            f.reject_route(Reply::Error {
                error: ErrorBody::new(ErrorCode::NotFound, "Missing default route")
                    .with_detail(serde_json::json!({"reason":"route_unavailable"})),
            })
            .await;
        }
        let error = f.wait_for(Stage::Disconnected).await.last_error.unwrap();
        assert_eq!(error.message, "Missing default route");
        assert_eq!(error.detail.unwrap()["reason"], "route_unavailable");
    })
    .await;
}

#[tokio::test]
async fn restore_dns_before_sign_in_and_resume_on_the_same_lease() {
    Fixture::recovery("sign-in", async |f, old, _child| {
        f.offline().await;
        // No switch, disconnect or child exit to trigger cleanup.
        f.release(old).await;
        f.expect_no_setup().await;
        assert!(!f.recorded());
        assert_eq!(f.status().await.stage, Stage::WaitingForNetwork);

        update(&f.network, Some(wifi()));
        let new = session("signed-in");
        let _new = f.connect(&new).await;
        assert_eq!(f.status().await.node_id, Some(f.nodes[0].clone()));
        f.disconnect(&new).await;
    })
    .await;
}

#[tokio::test]
async fn offline_core_exit_releases_the_old_session_and_waits_for_network() {
    Fixture::recovery("offline-exit", async |f, old, child| {
        let new = session("new");

        f.offline().await;
        drop(child);
        f.release(old).await;
        assert_eq!(f.status().await.stage, Stage::WaitingForNetwork);
        update(&f.network, Some(wifi()));
        let _new = f.connect(&new).await;
        f.disconnect(&new).await;
    })
    .await;
}

#[tokio::test]
async fn stale_or_incomplete_default_route_never_reaches_tun_up() {
    Fixture::recovery("route-settle", async |f, old, _tunnel| {
        let new = session("new");

        update(&f.network, Some(ethernet()));
        f.release(old).await;
        f.reject_route(Reply::PhysicalUplink(wifi().routers()))
            .await;
        let mut incomplete = ethernet().routers();
        incomplete.ipv4 = None;
        f.reject_route(Reply::PhysicalUplink(incomplete)).await;
        let _new = f.connect(&new).await;
        f.disconnect(&new).await;
    })
    .await;
}

#[tokio::test]
async fn recovery_switches_to_ipv6_dns_when_ipv4_disappears() {
    Fixture::recovery("dns-v6", async |f, old, _tunnel| {
        let new = session("v6");
        let mut ipv6_only = dual_stack();
        ipv6_only.ipv4 = None;
        update(&f.network, Some(ipv6_only));
        f.release(old).await;
        let _new = f.connect(&new).await;
        f.disconnect(&new).await;
    })
    .await;
}

#[tokio::test]
async fn recovery_waits_for_ipv6_even_when_ipv4_already_matches() {
    Fixture::recovery("route-settle-v6", async |f, old, _tunnel| {
        let new = session("new");
        update(&f.network, Some(dual_stack()));
        f.release(old).await;
        let mut stale = dual_stack().routers();
        stale.ipv6 = Some("fe80::2".parse().unwrap());
        f.reject_route(Reply::PhysicalUplink(stale)).await;
        f.reject_route(Reply::PhysicalUplink(wifi().routers()))
            .await;
        let _new = f.connect(&new).await;
        f.disconnect(&new).await;
    })
    .await;
}

#[tokio::test]
async fn lagged_state_subscriber_recovers_the_current_view() {
    use tp_contract::model::{Notice, NoticeSeverity, Topic};

    let config = daemon_config("lag");
    let mut daemon = Daemon::bootstrap_with_helper(config.clone(), &config.state_dir.join("h"))
        .await
        .unwrap();
    std::sync::Arc::get_mut(&mut daemon.shared).unwrap().bus = tp_bus::Bus::new(1);
    let shared = daemon.shared.clone();
    let bound = daemon.bind().await.unwrap();
    let (stop, stopping) = oneshot::channel();
    let task = tokio::spawn(bound.serve_with_network(stopping, Network::default));
    let client =
        Client::connect_with_topics(&config.socket_path, "test", &[Topic::State, Topic::Notice])
            .await
            .unwrap();
    let mut events = client.events();

    let connected = ConnectionView {
        stage: Stage::Connected,
        mode: Some(RunMode::Tun),
        node_id: Some(NodeId::new("test")),
        ..Default::default()
    };
    shared.publish_connection(&connected);
    assert_eq!(
        timeout(DEADLINE, events.recv()).await.unwrap().unwrap(),
        Event::State { view: connected }
    );

    // On the current-thread runtime the notice evicts the disconnect before IPC can read it.
    let disconnected = ConnectionView::default();
    let notice = Event::Notice {
        notice: Notice {
            severity: NoticeSeverity::Info,
            code: ErrorCode::Internal,
            message: "end".into(),
            at_ms: 1,
        },
    };
    shared.publish_connection(&disconnected);
    shared.bus.publish(notice.clone());

    let next = timeout(DEADLINE, events.recv()).await.unwrap().unwrap();
    let status = client.request(Request::Status).await.unwrap();
    assert_eq!(status, Response::Status(disconnected.clone()));
    assert_eq!(next, Event::State { view: disconnected });
    assert_eq!(
        timeout(DEADLINE, events.recv()).await.unwrap().unwrap(),
        notice
    );
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
    std::fs::remove_dir_all(config.state_dir).unwrap();
}

impl Fixture {
    async fn protected_connection(&mut self, session: &SessionRef) -> (UnixStream, Tunnel) {
        let (mut helper, control) = self.prepare(session).await;
        write_response_frame(&mut helper, &Reply::Ok).await;
        assert_eq!(
            self.wait_for(Stage::Connected).await.kill_switch,
            tp_contract::model::KillSwitch::Armed
        );
        (helper, control)
    }

    async fn confirm_block(&self) {
        let mut check = accept_status(&self.listener, None).await;
        assert!(matches!(
            read_request_frame(&mut check).await,
            Call::CheckProtection { .. }
        ));
        write_response_frame(&mut check, &Reply::Protection { active: true }).await;
    }

    async fn allow_direct(&mut self, reply: Reply) {
        let mut release = accept_status(&self.listener, None).await;
        assert!(matches!(
            read_request_frame(&mut release).await,
            Call::AllowDirect { .. }
        ));
        assert_eq!(
            self.status().await.kill_switch,
            tp_contract::model::KillSwitch::Unknown
        );
        write_response_frame(&mut release, &reply).await;
    }
}

#[tokio::test]
async fn protected_switch_checks_aliases_among_selected_pins() {
    use serde_json::json;
    let member = |host: &str| {
        json!({"protocol":"trojan",
        "settings":{"servers":[{"address":host,"port":443}]}})
    };
    let mut spec = tp_xrayconf::OutboundSpec {
        node_id: NodeId::new("group"),
        sniffing: None,
        tcp_rules: Vec::new(),
        outbound: json!({"outbounds":[member("portal.test"), member("portal.test.")]}),
    };
    let pins = crate::protection::Pins::from([
        ("portal.test".into(), vec!["192.0.2.1".parse().unwrap()]),
        ("portal.test.".into(), vec!["192.0.2.2".parse().unwrap()]),
    ]);
    let network = Network::default();
    let error = super::validate_pinned_routes(&spec, &network, &pins)
        .await
        .unwrap_err();
    assert!(error.message.contains("Conflicting addresses"));
    // A pin retained only for rolling back to the old portal must not block a switch.
    spec.outbound = member("portal.test");
    super::validate_pinned_routes(&spec, &network, &pins)
        .await
        .unwrap();
}

#[tokio::test]
async fn rejected_protected_switch_preserves_the_tunnel_and_selection() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start_with("bad-peer", "127.0.0.1", true).await;
        let old = session("original");
        let (_helper, _child) = f.protected_connection(&old).await;
        let file = f.config.state_dir.join("kill-switch.json");
        let saved = std::fs::read(&file).unwrap();
        let Response::NodesImported { ids, .. } = f
            .client
            .request(Request::ImportNodes {
                payload:
                    "trojan://test@127.0.0.1:53#unsupported\ntrojan://test@localhost:444#valid"
                        .into(),
            })
            .await
            .unwrap()
        else {
            panic!("missing imported portal")
        };
        // A valid switch that cannot save its selection must roll back the
        // new localhost pin before the old tunnel continues.
        let settings = f.config.settings_path();
        let backup = settings.with_extension("backup");
        std::fs::rename(&settings, &backup).unwrap();
        std::fs::create_dir(&settings).unwrap();
        let error = f
            .client
            .request(Request::SwitchNode {
                mode: RunMode::Tun,
                node_id: ids[1].clone(),
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        assert_eq!(std::fs::read(&file).unwrap(), saved);
        std::fs::remove_dir(&settings).unwrap();
        std::fs::rename(backup, settings).unwrap();

        for offline in [false, true] {
            let before = if offline {
                f.offline().await
            } else {
                f.status().await
            };
            let error = f
                .client
                .request(Request::SwitchNode {
                    mode: RunMode::Tun,
                    node_id: ids[0].clone(),
                })
                .await
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            assert_eq!(f.status().await, before);
            assert_eq!(
                tp_settings::load(&f.config.settings_path())
                    .unwrap()
                    .selected_node
                    .as_ref(),
                Some(&f.nodes[0])
            );
        }
        let mut release = f.client.submit(Request::Disconnect).await.unwrap();
        write_response_frame(&mut f.down(&old, false).await, &failed_dns()).await;
        let mut retry = f.down(&old, false).await;
        let pending = f.status().await;
        assert_eq!(pending.stage, Stage::Disconnecting);
        assert_eq!(pending.kill_switch, tp_contract::model::KillSwitch::Armed);
        write_response_frame(&mut retry, &Reply::Ok).await;
        f.confirm_block().await;
        f.allow_direct(Reply::Ok).await;
        release.next_reply().await.unwrap();
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn protected_switch_crash_retry_and_explicit_release() {
    use tp_contract::model::KillSwitch;
    timeout(DEADLINE, async {
        let mut f = Fixture::start_with("protected", "localhost", true).await;
        let old = session("old");
        let (_helper, _child) = f.protected_connection(&old).await;
        let request = Request::PatchSettings {
            patch: tp_contract::model::SettingsPatch {
                kill_switch: Some(false),
                ..Default::default()
            },
        };
        assert!(f.client.request(request).await.is_err());
        let next = session("next");
        let mut switching = f.switch(&f.nodes[1]).await;
        f.release(&old).await;
        f.confirm_block().await;
        let (_second_helper, child) = f.protected_connection(&next).await;
        assert!(matches!(
            switching.next_reply().await.unwrap(),
            Response::Status(_)
        ));
        drop(child);
        f.release(&next).await;
        f.confirm_block().await;
        assert_eq!(
            f.wait_for(Stage::Disconnected).await.kill_switch,
            KillSwitch::Armed
        );
        let proxy = Request::Connect {
            node_id: f.nodes[0].clone(),
            mode: RunMode::Proxy,
        };
        assert_eq!(
            f.client.request(proxy).await.unwrap_err().code,
            ErrorCode::Conflict
        );
        let retry = Request::Connect {
            node_id: f.nodes[1].clone(),
            mode: RunMode::Tun,
        };
        f.client.request(retry).await.unwrap();
        let recovered = session("recovered");
        let (helper, _live) = f.protected_connection(&recovered).await;
        drop(helper);
        write_response_frame(&mut f.down(&recovered, true).await, &Reply::Ok).await;
        f.confirm_block().await;
        assert_eq!(
            f.wait_for(Stage::Disconnected).await.kill_switch,
            KillSwitch::Armed
        );
        let updater = File::open(f.config.state_dir.join("Synthetic.app")).unwrap();
        assert_update_blocked(&updater);
        let mut failed = f.client.submit(Request::Disconnect).await.unwrap();
        f.allow_direct(failed_dns()).await;
        assert!(failed.next_reply().await.is_err());
        assert_eq!(f.status().await.kill_switch, KillSwitch::Unknown);
        assert_update_blocked(&updater);
        let mut released = f.client.submit(Request::Disconnect).await.unwrap();
        f.allow_direct(Reply::Ok).await;
        let Response::Status(view) = released.next_reply().await.unwrap() else {
            panic!("missing release")
        };
        assert_eq!(view.kill_switch, KillSwitch::Enabled);
        assert!(view.last_error.is_none());
        assert!(!f.config.state_dir.join("kill-switch.json").exists());
        acquire_update(&updater).await;
        f.finish().await;
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn protected_network_recovery_preserves_block_on_commit_failure() {
    use tp_contract::model::KillSwitch;
    timeout(DEADLINE, async {
        let mut f = Fixture::start_with("guard-recovery", "localhost", true).await;
        let old = session("old");
        let (_helper, _child) = f.protected_connection(&old).await;
        assert_eq!(f.offline().await.kill_switch, KillSwitch::Armed);
        update(&f.network, Some(ethernet()));
        f.release(&old).await;
        f.confirm_block().await;
        let new = session("new");
        let (mut commit, _child) = f.prepare(&new).await;
        write_response_frame(&mut commit, &failed_dns()).await;
        let mut down = f.down(&new, false).await;
        assert_eq!(f.status().await.kill_switch, KillSwitch::Unknown);
        write_response_frame(&mut down, &Reply::Ok).await;
        f.confirm_block().await;
        assert_eq!(
            f.wait_for(Stage::Disconnected).await.kill_switch,
            KillSwitch::Armed
        );
        let mut release = f.client.submit(Request::Disconnect).await.unwrap();
        f.allow_direct(Reply::Ok).await;
        release.next_reply().await.unwrap();
        f.finish().await;
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn protected_recovery_can_switch_back_to_a_pinned_hostname_during_commit() {
    timeout(DEADLINE, async {
        let mut f = Fixture::start_with("back", "localhost", true).await;
        let old = session("original");
        let (_helper, _child) = f.protected_connection(&old).await;
        f.offline().await;
        f.switch(&f.nodes[1]).await.next_reply().await.unwrap();
        f.release(&old).await;
        f.confirm_block().await;
        update(&f.network, Some(ethernet()));
        let literal = session("literal");
        let (_commit, _child) = f.prepare(&literal).await;
        f.switch(&f.nodes[0]).await.next_reply().await.unwrap();
        f.release(&literal).await;
        f.confirm_block().await;
        let restored = session("restored");
        let (_helper, _child) = f.protected_connection(&restored).await;
        assert_eq!(f.status().await.node_id.as_ref(), Some(&f.nodes[0]));
        let mut release = f.client.submit(Request::Disconnect).await.unwrap();
        f.release(&restored).await;
        f.confirm_block().await;
        f.allow_direct(Reply::Ok).await;
        release.next_reply().await.unwrap();
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn local_direct_uses_the_selected_portal_on_a_protected_switch() {
    use tp_contract::model::{LocalRule, Route};
    timeout(DEADLINE, async {
        let mut f = Fixture::start_with("route-guard", "127.0.0.1", true).await;
        let first = session("initial");
        let (_helper, _child) = f.protected_connection(&first).await;
        let config = || std::fs::read(f.config.active_config_path()).unwrap();
        let before = config();
        f.client
            .request(Request::AddLocalRule {
                rule: LocalRule {
                    target: "allowed.test".into(),
                    kind: tp_contract::model::LocalKind::Exact,
                    route: Route::Direct,
                },
            })
            .await
            .unwrap();
        assert!(matches!(
            f.client.request(Request::GetRouting).await.unwrap(),
            Response::Routing {
                unconfirmed: false,
                ..
            }
        ));
        let replacement: serde_json::Value = serde_json::from_slice(
            &std::fs::read(f.config.xray_bin.with_extension("routing")).unwrap(),
        )
        .unwrap();
        let live = replacement["routing"]["rules"].as_array().unwrap();
        let added = live
            .iter()
            .find(|r| r["domain"][0] == "full:allowed.test")
            .unwrap();
        assert_eq!(added["outboundTag"], live.last().unwrap()["outboundTag"]);
        assert_ne!(added["outboundTag"], tp_xrayconf::DIRECT_TAG);
        assert!(live
            .iter()
            .any(|r| r["network"] == "udp" && r["port"] == 443));
        let Response::DomainCheck { decision } = f
            .client
            .request(Request::CheckDomain {
                domain: "allowed.test".into(),
                mode: RunMode::Proxy,
            })
            .await
            .unwrap()
        else {
            panic!()
        };
        assert!(!decision.protected);
        assert_eq!(decision.route, Some(Route::Direct));
        assert_eq!(before, config());
        let mut switch = f.switch(&f.nodes[1]).await;
        f.release(&first).await;
        f.confirm_block().await;
        let next = session("next");
        let (_helper, _child) = f.protected_connection(&next).await;
        switch.next_reply().await.unwrap();
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(f.config.active_config_path()).unwrap()).unwrap();
        let rules = json["routing"]["rules"].as_array().unwrap();
        let local = rules
            .iter()
            .find(|r| r["domain"][0] == "full:allowed.test")
            .unwrap();
        assert_eq!(local["network"], "tcp");
        assert_eq!(local["outboundTag"], rules.last().unwrap()["outboundTag"]);
        assert_ne!(local["outboundTag"], tp_xrayconf::DIRECT_TAG);
        let mut release = f.client.submit(Request::Disconnect).await.unwrap();
        f.release(&next).await;
        f.confirm_block().await;
        f.allow_direct(Reply::Ok).await;
        release.next_reply().await.unwrap();
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn failed_replacement_preserves_the_tunnel_and_marks_saved_rules_unconfirmed() {
    use tp_contract::model::{LocalKind, LocalRule, Route};
    timeout(DEADLINE, async {
        let mut f = Fixture::start("live-failure").await;
        let rule = LocalRule {
            kind: LocalKind::Exact,
            target: "example.test".into(),
            route: Route::Block,
        };
        let add = Request::AddLocalRule { rule: rule.clone() };
        let invalid = f
            .client
            .request(Request::CheckDomain {
                domain: "https://bad.test".into(),
                mode: RunMode::Tun,
            })
            .await
            .unwrap_err();
        assert_eq!(invalid.code, ErrorCode::InvalidRequest);
        let snapshot = f.client.request(Request::GetRouting).await.unwrap_err();
        assert_eq!(snapshot.detail.unwrap()["reason"], "routing_busy");
        let busy = f.client.request(add.clone()).await.unwrap_err();
        assert_eq!(busy.detail.unwrap()["reason"], "routing_busy");
        assert!(tp_settings::load(&f.config.settings_path())
            .unwrap()
            .local_rules
            .is_empty());
        let first = session("first");
        let _child = f.connect(&first).await;
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(f.config.active_config_path()).unwrap()).unwrap();
        let socket = std::path::Path::new(config["api"]["listen"].as_str().unwrap());
        assert_eq!(
            socket
                .parent()
                .unwrap()
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let before = f.status().await;
        let flag = f.config.xray_bin.with_extension("reject");
        std::fs::write(&flag, []).unwrap();
        let failed = f.client.request(add).await.unwrap_err();
        assert!(matches!(
            f.client.request(Request::GetRouting).await.unwrap(),
            Response::Routing {
                unconfirmed: true,
                ..
            }
        ));
        assert_eq!(failed.detail.unwrap()["reason"], "routing_not_applied");
        assert_eq!(
            tp_settings::load(&f.config.settings_path())
                .unwrap()
                .local_rules,
            std::slice::from_ref(&rule)
        );
        let check = f
            .client
            .request(Request::CheckDomain {
                domain: rule.target.clone(),
                mode: RunMode::Tun,
            })
            .await
            .unwrap_err();
        assert_eq!(check.detail.unwrap()["reason"], "routing_not_applied");
        std::fs::remove_file(flag).unwrap();
        f.client
            .request(Request::RemoveLocalRules { rules: vec![rule] })
            .await
            .unwrap();
        assert!(matches!(
            f.client.request(Request::GetRouting).await.unwrap(),
            Response::Routing {
                unconfirmed: false,
                ..
            }
        ));
        let replacement: serde_json::Value = serde_json::from_slice(
            &std::fs::read(f.config.xray_bin.with_extension("routing")).unwrap(),
        )
        .unwrap();
        let rules = replacement["routing"]["rules"].as_array().unwrap();
        assert!(rules.iter().any(|r| r["port"] == 53));
        assert!(!rules
            .iter()
            .any(|r| r["domain"].is_array() || r["port"] == 443));
        let after = f.status().await;
        assert_eq!(after.stage, Stage::Connected);
        assert_eq!(after.datapath.pid, before.datapath.pid);
        f.disconnect(&first).await;
        assert!(!socket.exists());
        f.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stalled_route_check_times_out_and_a_new_edit_cancels_it() {
    Fixture::recovery("check-cancel", async |f, owned, _tunnel| {
        let config: serde_json::Value =
            serde_json::from_slice(&std::fs::read(f.config.active_config_path()).unwrap()).unwrap();
        // Accept connections on the private fixture socket without replying.
        let socket = config["api"]["listen"].as_str().unwrap();
        std::fs::remove_file(socket).unwrap();
        let api = UnixListener::bind(socket).unwrap();
        let client = Client::connect(&f.config.socket_path, "check")
            .await
            .unwrap();
        let request = Request::CheckDomain {
            domain: "name.test".into(),
            mode: RunMode::Tun,
        };
        let error = timeout(Duration::from_secs(2), client.request(request.clone()))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::DatapathUnavailable);
        drop(api.accept().await.unwrap());

        let check = tokio::spawn(async move { client.request(request).await });
        let _unanswered = api.accept().await.unwrap();
        let busy = f
            .client
            .request(Request::CheckDomain {
                domain: "another.test".into(),
                mode: RunMode::Proxy,
            })
            .await
            .unwrap_err();
        assert_eq!(busy.detail.unwrap()["reason"], "routing_busy");
        f.client
            .request(Request::SetRoutingSource { source: None })
            .await
            .unwrap();
        assert_eq!(
            check.await.unwrap().unwrap_err().detail.unwrap()["reason"],
            "routing_busy"
        );
        assert_eq!(f.status().await.stage, Stage::Connected);
        f.disconnect(owned).await;
    })
    .await;
}

#[tokio::test]
async fn stalled_routing_update_does_not_delay_disconnect_or_queue_more_edits() {
    use tp_contract::model::{LocalKind, LocalRule, Route};
    timeout(DEADLINE, async {
        let mut f = Fixture::start("live-stall").await;
        let first = session("first");
        let _child = f.connect(&first).await;
        let edit = Client::connect(&f.config.socket_path, "edit")
            .await
            .unwrap();
        std::fs::write(f.config.xray_bin.with_extension("stall"), []).unwrap();
        let request = Request::AddLocalRule {
            rule: LocalRule {
                kind: LocalKind::Exact,
                target: "test.example".into(),
                route: Route::Block,
            },
        };
        let update = tokio::spawn(async move { edit.request(request).await });
        while !f.config.xray_bin.with_extension("routing").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        timeout(Duration::from_secs(2), async {
            let snapshot = f.client.request(Request::GetRouting).await.unwrap();
            assert!(matches!(
                snapshot,
                Response::Routing {
                    unconfirmed: true,
                    ..
                }
            ));
            for req in [
                Request::SetRoutingSource { source: None },
                Request::CheckDomain {
                    domain: "test.example".into(),
                    mode: RunMode::Tun,
                },
            ] {
                let error = f.client.request(req).await.unwrap_err();
                assert_eq!(error.detail.unwrap()["reason"], "routing_busy");
            }
            f.disconnect(&first).await;
            let error = update.await.unwrap().unwrap_err();
            assert_eq!(error.detail.unwrap()["reason"], "routing_not_applied");
            let after = f.client.request(Request::GetRouting).await.unwrap();
            assert!(
                matches!(after, Response::Routing { unconfirmed: false, local_rules, .. }
                if local_rules.len() == 1)
            );
        })
        .await
        .unwrap();
        f.finish().await;
    })
    .await
    .unwrap();
}

#[test]
fn tunnel_without_tls_visibility_does_not_apply_domain_blocks() {
    use tp_contract::model::{Route, RuleOrigin, TcpAction, TcpMatch, TcpRule};
    let mut rules = vec![TcpRule {
        matcher: TcpMatch::Domains(vec!["full:example.test".into()]),
        action: TcpAction::Block,
    }];
    assert_eq!(
        super::check::ip_only(&rules).route,
        Some(Route::SelectedProxy)
    );
    rules.push(TcpRule {
        matcher: TcpMatch::Ips(vec!["192.0.2.1".into()]),
        action: TcpAction::Direct,
    });
    let decision = super::check::ip_only(&rules);
    assert_eq!(decision.origin, RuleOrigin::DependsOnIp);
    assert_eq!(decision.route, None);
}
