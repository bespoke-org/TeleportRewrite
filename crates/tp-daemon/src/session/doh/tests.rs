use super::*;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_rustls::{rustls, TlsAcceptor};
use tp_contract::model::{LogLevel, NodeId};

fn question(name: &str, kind: u8) -> Vec<u8> {
    let mut q = vec![1, 2, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, name.len() as u8];
    q.extend_from_slice(name.as_bytes());
    q.extend_from_slice(b"\x04test\0");
    q.extend([0, kind, 0, 1]);
    q
}

async fn headers(stream: &mut (impl tokio::io::AsyncBufRead + Unpin)) -> Vec<String> {
    let mut lines = Vec::new();
    loop {
        let mut line = String::new();
        assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            return lines;
        }
        lines.push(line.trim().to_ascii_lowercase());
    }
}

// Stand in for a portal and the two DoH origins. No system lookup or Internet socket.
async fn respond(stream: TcpStream, tls: TlsAcceptor, seen: mpsc::UnboundedSender<String>) {
    let mut stream = BufReader::new(stream);
    let connect = headers(&mut stream).await;
    let host = connect[0].split_whitespace().nth(1).unwrap();
    let first = host == "one.test:443";
    assert!(first || host == "two.test:8443");
    stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .unwrap();
    let Ok(stream) = tls.accept(stream).await else {
        return;
    };
    let mut stream = BufReader::new(stream);
    let lines = headers(&mut stream).await;
    assert_eq!(lines[0], "post /dns-query?token=private http/1.1");
    assert!(lines.contains(&format!("content-type: {MEDIA}")));
    let n: usize = lines
        .iter()
        .find_map(|s| s.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    let mut packet = vec![0; n];
    stream.read_exact(&mut packet).await.unwrap();
    let q = Message::from_slice(&packet)
        .unwrap()
        .sole_question()
        .unwrap();
    let name = q.qname().to_string();
    seen.send(format!("{host} {name}")).unwrap();
    if first && name.starts_with("timeout.") {
        tokio::time::sleep(Duration::from_secs(3)).await;
        return;
    }
    let status = if first && name.starts_with("redirect.") {
        "302 Found\r\nLocation: https://one.test/other"
    } else {
        "200 OK"
    };
    let code = match name.split('.').next().unwrap() {
        "fail" => 2,
        "retry" if first => 2,
        "absent" => 3,
        _ => 0,
    };
    let mut response = MessageBuilder::new_vec()
        .start_answer(
            Message::from_slice(&packet).unwrap(),
            Rcode::masked_from_int(code),
        )
        .unwrap()
        .finish();
    response[3] |= 0x80;
    if first && name.starts_with("truncated.") {
        response[2] |= 0x02;
    }
    if first && name.starts_with("mismatch.") {
        response[0] ^= 1;
    }
    if code == 0 && !name.starts_with("empty.") {
        let data: &[u8] = match q.qtype().to_int() {
            1 if first && name.starts_with("malformed.") => &[192, 0, 2],
            1 => &[192, 0, 2, 7],
            28 => &[0x20; 16],
            16 => b"\x02ok",
            65 => &[0, 1, 0],
            _ => panic!("unexpected type"),
        };
        response[7] = 1;
        response.extend([0xc0, 12]);
        response.extend(q.qtype().to_int().to_be_bytes());
        response.extend([0, 1, 0, 0, 0, 60, 0, data.len() as u8]);
        response.extend(data);
    }
    let head = format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: {MEDIA}\r\nContent-Length: {}\r\n\r\n",response.len());
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&response).await.unwrap();
    stream.shutdown().await.unwrap();
}

fn test_addresses() -> [std::net::SocketAddr; 3] {
    let sockets = [(); 3].map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
    sockets
        .each_ref()
        .map(|socket| socket.local_addr().unwrap())
}

#[tokio::test]
#[ignore = "requires bundled Xray"]
async fn routed_profile_dns() {
    timeout(Duration::from_secs(25), loopback()).await.unwrap();
}

async fn loopback() {
    let keys =
        rcgen::generate_simple_self_signed(vec!["one.test".into(), "two.test".into()]).unwrap();
    let root = reqwest::Certificate::from_der(keys.cert.der()).unwrap();
    let tls = test_server(keys);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (seen, mut calls) = mpsc::unbounded_channel();
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        let mut requests = JoinSet::new();
        while let Ok((stream, _)) = listener.accept().await {
            requests.spawn(respond(stream, tls.clone(), seen.clone()));
        }
    });
    let policy = serde_json::from_value(json!({
        "servers": ["https://one.test/dns-query?token=private", "https://two.test:8443/dns-query?token=private"],
        "queryStrategy": "UseIP"
    })).unwrap();
    let dns = Forwarder::bind(policy, RunMode::Tun, &[], || {
        Client::builder().add_root_certificate(root.clone())
    })
    .await
    .unwrap();
    let [api, listen, route] = (0..100)
        .map(|_| test_addresses())
        .find(|addresses| std::net::UdpSocket::bind(addresses[1]).is_ok())
        .unwrap();
    let config = tp_xrayconf::generate_tun(&tp_xrayconf::TunConfigInputs {
        api_listen: api,
        selected: tp_xrayconf::OutboundSpec {
            node_id: NodeId::new("group"),
            sniffing: None,
            outbound: json!({
                "outbounds":[{"protocol":"http","tag":"member","settings":{
                    "servers":[{"address":"portal.test","port":port}]
                }}],
                "routing":{"balancers":[{"tag":"auto","selector":["member"]}]}
            }),
        },
        profile_dns: Some(dns.config.clone()),
        proxy_dns: [("portal.test".into(), vec!["127.0.0.1".parse().unwrap()])].into(),
        log_level: LogLevel::Info,
        addresses: vec!["198.18.0.1/15".into()],
        gateway: "198.18.0.1".into(),
        mtu: 1420,
        dns_server_addr: "::1".parse().unwrap(),
        dns_upstream: "127.0.0.1".parse().unwrap(),
        physical_interface: "lo0".into(),
    })
    .unwrap();
    assert!(!config.contains("private"));
    let mut config: Value = serde_json::from_str(&config).unwrap();
    // Replace the TUN packet source. Deny unmatched traffic, including any
    // missing DoH route that would otherwise use the first group member.
    config["inbounds"][0] = json!({"tag":tp_xrayconf::TUN_TAG,"protocol":"dokodemo-door",
        "listen":"127.0.0.1","port":listen.port(),"settings":{"address":"::1","port":53,"network":"tcp,udp"}});
    config["outbounds"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"tag":"deny","protocol":"blackhole"}));
    // No tag-only route matches this inbound. IPIfNonMatch must ask the
    // profile resolver before the synthetic IP rule can discard its traffic.
    config["inbounds"].as_array_mut().unwrap().push(json!({
        "tag":"route-test","listen":"127.0.0.1","port":route.port(),"protocol":"dokodemo-door",
        "settings":{"address":"route.test","port":443,"network":"tcp"}
    }));
    config["routing"]["rules"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "type":"field","inboundTag":["route-test"],"ip":["192.0.2.7"],"outboundTag":"deny"
        }));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("xray.json");
    std::fs::write(&path, config.to_string()).unwrap();
    let mut process = tp_xray::start(&tp_xray::DatapathSpec {
        xray_bin: std::env::var_os("TP_XRAY_BIN")
            .or_else(|| std::env::var_os("XRAY_BIN"))
            .unwrap_or_else(|| "xray".into())
            .into(),
        config_path: path,
        socks_addr: listen,
        required_addrs: vec![api],
        log_level: LogLevel::Info,
        tun_fd: None,
    })
    .await
    .unwrap();
    process.wait_ready().await.unwrap();
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.connect(listen).await.unwrap();
    for (name, kind, rcode, count, retry) in [
        ("portal", 1, 0, 1, false),
        ("ipv4", 1, 0, 1, false),
        ("ipv6", 28, 0, 1, false),
        ("txt", 16, 0, 1, false),
        ("https", 65, 0, 1, false),
        ("retry", 1, 0, 1, true),
        ("fail", 16, 2, 0, true),
        ("absent", 16, 3, 0, false),
        ("empty", 65, 0, 0, false),
        ("mismatch", 16, 0, 1, true),
        ("malformed", 1, 0, 1, true),
        ("truncated", 65, 0, 1, true),
        ("redirect", 65, 0, 1, true),
        ("timeout", 1, 0, 1, true),
    ] {
        let query = question(name, kind);
        socket.send(&query).await.unwrap();
        let mut buf = [0; 512];
        let n = timeout(Duration::from_secs(6), socket.recv(&mut buf))
            .await
            .unwrap_or_else(|_| panic!("missing reply for {name}"))
            .unwrap();
        let reply = Message::from_slice(&buf[..n]).unwrap();
        assert!(reply.is_answer(Message::from_slice(&query).unwrap()));
        assert_eq!(
            (
                reply.header().rcode().to_int(),
                reply.header_counts().ancount()
            ),
            (rcode, count),
            "{name}"
        );
        if name != "portal" {
            assert_eq!(
                calls.try_recv().unwrap(),
                format!("one.test:443 {name}.test")
            );
            if retry {
                assert_eq!(
                    calls.try_recv().unwrap(),
                    format!("two.test:8443 {name}.test")
                );
            }
        }
        assert!(calls.try_recv().is_err());
    }
    let mut tcp = TcpStream::connect(listen).await.unwrap();
    for (name, kind) in [("address", 1), ("text", 16), ("service", 65)] {
        let answer = tcp_query(&mut tcp, name, kind).await;
        assert_eq!(
            Message::from_slice(&answer)
                .unwrap()
                .header_counts()
                .ancount(),
            1
        );
        assert_eq!(
            calls.try_recv().unwrap(),
            format!("one.test:443 {name}.test")
        );
    }
    let mut routed = TcpStream::connect(route).await.unwrap();
    routed.write_all(b"test").await.unwrap();
    assert_eq!(calls.recv().await.unwrap(), "one.test:443 route.test");
    process.stop().await.unwrap();
}

fn test_server(keys: rcgen::CertifiedKey<rcgen::KeyPair>) -> TlsAcceptor {
    // Use the same provider as the client for this isolated test server.
    #[allow(deprecated)]
    let server = rustls::ServerConfig::builder_with_provider(
        rustls::crypto::ring::default_provider().into(),
    )
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![keys.cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(keys.signing_key.serialize_der()).into(),
    )
    .unwrap();
    TlsAcceptor::from(Arc::new(server))
}

#[tokio::test]
async fn untrusted_resolver_cannot_supply_an_answer() {
    let tls = test_server(rcgen::generate_simple_self_signed(vec!["one.test".into()]).unwrap());
    let policy = serde_json::from_value(json!({"servers":["https://one.test/dns-query"]})).unwrap();
    let dns = Forwarder::start(policy, RunMode::Proxy, &[]).await.unwrap();
    let listener = tokio::net::UnixListener::bind(&dns.config.destinations[0].socket).unwrap();
    let reject = async {
        let (stream, _) = listener.accept().await.unwrap();
        assert!(tls.accept(stream).await.is_err());
    };
    let lookup = async {
        let mut stream = TcpStream::connect(("127.0.0.1", dns.config.port))
            .await
            .unwrap();
        let reply = tcp_query(&mut stream, "untrusted", 1).await;
        assert_eq!(
            Message::from_slice(&reply).unwrap().header().rcode(),
            Rcode::SERVFAIL
        );
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(reject, lookup);
    })
    .await
    .unwrap();
}

async fn tcp_query(stream: &mut TcpStream, name: &str, kind: u8) -> Vec<u8> {
    let q = question(name, kind);
    stream.write_u16(q.len() as u16).await.unwrap();
    stream.write_all(&q).await.unwrap();
    let mut reply = vec![0; stream.read_u16().await.unwrap() as usize];
    stream.read_exact(&mut reply).await.unwrap();
    assert!(Message::from_slice(&reply)
        .unwrap()
        .is_answer(Message::from_slice(&q).unwrap()));
    reply
}

#[tokio::test]
async fn non_address_relay_survives_a_gap_between_queries() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut stream = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (peer, _) = listener.accept().await.unwrap();
    let handler = tokio::spawn(handle(peer, Arc::new(vec![])));
    tcp_query(&mut stream, "first", 16).await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::task::yield_now().await;
    tokio::time::resume();
    tcp_query(&mut stream, "second", 65).await;
    drop(stream);
    handler.await.unwrap().unwrap();
}

#[tokio::test]
async fn idle_tunnel_relays_leave_capacity_for_address_queries() {
    // No Xray is running. Each lookup must still receive a prompt SERVFAIL.
    let policy = serde_json::from_value(json!({"servers":["https://one.test/dns-query"]})).unwrap();
    let dns = Forwarder::start(policy, RunMode::Tun, &[]).await.unwrap();
    let mut idle = Vec::new();
    timeout(Duration::from_secs(8), async {
        for _ in 0..CONNECTION_LIMIT {
            let mut s = TcpStream::connect(("127.0.0.1", dns.config.relay_port.unwrap()))
                .await
                .unwrap();
            tcp_query(&mut s, "text", 16).await;
            idle.push(s);
        }
        let mut s = TcpStream::connect(("127.0.0.1", dns.config.port))
            .await
            .unwrap();
        let reply = tcp_query(&mut s, "address", 1).await;
        assert_eq!(
            Message::from_slice(&reply).unwrap().header().rcode(),
            Rcode::SERVFAIL
        );
    })
    .await
    .unwrap();
}
