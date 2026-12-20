use super::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_rustls::{rustls, TlsAcceptor};
use tp_contract::model::{LogLevel, NodeId, RunMode};

fn question(name: &str, kind: Rtype) -> Vec<u8> {
    let mut q = vec![1, 2, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, name.len() as u8];
    q.extend_from_slice(name.as_bytes());
    q.extend_from_slice(b"\x04test\0");
    q.extend(kind.to_int().to_be_bytes());
    q.extend([0, 1]);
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
async fn respond(
    stream: TcpStream,
    tls: TlsAcceptor,
    seen: mpsc::UnboundedSender<String>,
    attempts: Arc<AtomicUsize>,
) {
    let mut stream = BufReader::new(stream);
    let connect = headers(&mut stream).await;
    let host = connect[0].split_whitespace().nth(1).unwrap();
    if matches!(
        host,
        "route.test:443"
            | "service.test:443"
            | "192.0.2.7:443"
            | "fail.test:443"
            | "unrelated.test:443"
    ) {
        seen.send(format!("CONNECT {host}")).unwrap();
        stream
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nok")
            .await
            .unwrap();
        return;
    }
    let first = matches!(host, "one.test:443" | "192.0.2.53:443");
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
    assert_eq!(
        lines[0],
        if first {
            "post /dns-query?token=private http/1.1"
        } else {
            "post /other?token=second http/1.1"
        }
    );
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
        "fail" => Rcode::SERVFAIL,
        "recover" if attempts.fetch_add(1, Ordering::Relaxed) < 2 => Rcode::SERVFAIL,
        "retry" if first => Rcode::SERVFAIL,
        "absent" => Rcode::NXDOMAIN,
        _ => Rcode::NOERROR,
    };
    let mut response = MessageBuilder::new_vec()
        .start_answer(Message::from_slice(&packet).unwrap(), code)
        .unwrap()
        .finish();
    response[3] |= 0x80;
    if first && name.starts_with("truncated.") {
        response[2] |= 0x02;
    }
    if first && name.starts_with("mismatch.") {
        response[0] ^= 1;
    }
    if code == Rcode::NOERROR
        && !name.starts_with("empty.")
        && !(name == "service.test" && q.qtype() == Rtype::AAAA)
    {
        let large = [vec![224u8], vec![b'a'; 224]].concat().repeat(4);
        let kind = if first && name == "family.test" {
            Rtype::AAAA
        } else {
            q.qtype()
        };
        let data: &[u8] = match kind {
            Rtype::A if first && name.starts_with("malformed.") => &[192, 0, 2],
            Rtype::A => &[192, 0, 2, 7],
            Rtype::AAAA => &[0x20; 16],
            Rtype::TXT if name == "large.test" => &large,
            Rtype::TXT => b"\x02ok",
            Rtype::HTTPS => &[0, 1, 0],
            _ => panic!("unexpected type"),
        };
        response[7] = 1;
        let alias = b"\x05alias\x04test\0";
        if name == "chain.test" {
            response[7] = 2;
            response.extend([0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 60, 0, alias.len() as u8]);
            response.extend(alias);
        }
        if name == "chain.test"
            || (first && matches!(name.as_str(), "owner.test" | "unrelated.test"))
        {
            response.extend(alias);
        } else {
            response.extend([0xc0, 12]);
        }
        response.extend(kind.to_int().to_be_bytes());
        let class = if first && name == "class.test" { 3 } else { 1 };
        response.extend([0, class, 0, 0, 0, 60]);
        response.extend((data.len() as u16).to_be_bytes());
        response.extend(data);
    }
    if first && name.starts_with("trailing.") {
        response.extend_from_slice(b"trailing-data");
    }
    if name.starts_with("opt.") {
        // Only the second resolver returns a single valid OPT.
        response[11] = if first { 2 } else { 1 };
        for _ in 0..response[11] {
            response.extend([0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 0]);
        }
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

fn xray_bin() -> std::path::PathBuf {
    std::env::var_os("TP_XRAY_BIN")
        .or_else(|| std::env::var_os("XRAY_BIN"))
        .unwrap_or_else(|| "xray".into())
        .into()
}

async fn test_portal(
    tasks: &mut JoinSet<()>,
) -> (u16, reqwest::Certificate, mpsc::UnboundedReceiver<String>) {
    let keys = rcgen::generate_simple_self_signed(vec![
        "one.test".into(),
        "two.test".into(),
        "192.0.2.53".into(),
    ])
    .unwrap();
    let root = reqwest::Certificate::from_der(keys.cert.der()).unwrap();
    let tls = test_server(keys);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (seen, calls) = mpsc::unbounded_channel();
    tasks.spawn(async move {
        let attempts = Arc::new(AtomicUsize::new(0));
        let mut requests = JoinSet::new();
        while let Ok((stream, _)) = listener.accept().await {
            requests.spawn(respond(stream, tls.clone(), seen.clone(), attempts.clone()));
        }
    });
    (port, root, calls)
}

async fn loopback() {
    let mut tasks = JoinSet::new();
    let (port, root, mut calls) = test_portal(&mut tasks).await;
    let policy = serde_json::from_value(json!({
        "servers": ["https://one.test/dns-query?token=private", "https://two.test:8443/other?token=second"],
        "queryStrategy": "UseIP"
    })).unwrap();
    let pins: Pins = [
        ("portal.test".into(), vec!["127.0.0.1".parse().unwrap()]),
        (
            "many.test.".into(),
            (1..=20)
                .map(|i| IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, i]))
                .collect(),
        ),
    ]
    .into();
    let dns = Forwarder::bind(policy, Some(&pins), &[], || {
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
        dns: tp_xrayconf::SessionDns {
            profile: Some(dns.config.clone()),
            pins,
        },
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
    let handlers = config["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["protocol"] == "dns");
    assert_eq!(handlers.clone().count(), 2);
    for handler in handlers {
        assert_eq!(handler["sendThrough"], "127.0.0.1");
        assert_eq!(handler["settings"]["rewriteAddress"], "127.0.0.1");
    }
    // Replace the TUN packet source. Deny unmatched traffic, including any
    // missing DoH route that would otherwise use the first group member.
    config["inbounds"][0] = json!({"tag":tp_xrayconf::TUN_TAG,"protocol":"dokodemo-door",
        "listen":"127.0.0.1","port":listen.port(),"settings":{"address":"::1","port":53,"network":"tcp,udp"}});
    config["outbounds"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"tag":"deny","protocol":"blackhole"}));
    // No tag-only route matches this inbound. IPIfNonMatch must ask the
    // profile resolver to select the member instead of the default deny outbound.
    config["inbounds"].as_array_mut().unwrap().push(json!({
        "tag":"route-test","listen":"127.0.0.1","port":route.port(),"protocol":"dokodemo-door",
        "settings":{"address":"route.test","port":443,"network":"tcp"}
    }));
    config["routing"]["rules"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "type":"field","inboundTag":["route-test"],"ip":["192.0.2.7"],"outboundTag":"member"
        }));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("xray.json");
    std::fs::write(&path, config.to_string()).unwrap();
    let mut process = tp_xray::start(&tp_xray::DatapathSpec {
        xray_bin: xray_bin(),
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
        ("portal", Rtype::A, Rcode::NOERROR, 1, false),
        ("ipv4", Rtype::A, Rcode::NOERROR, 1, false),
        ("ipv6", Rtype::AAAA, Rcode::NOERROR, 1, false),
        ("txt", Rtype::TXT, Rcode::NOERROR, 1, false),
        ("https", Rtype::HTTPS, Rcode::NOERROR, 1, false),
        ("retry", Rtype::A, Rcode::NOERROR, 1, true),
        ("fail", Rtype::TXT, Rcode::SERVFAIL, 0, true),
        ("recover", Rtype::A, Rcode::SERVFAIL, 0, true),
        ("recover", Rtype::A, Rcode::NOERROR, 1, false),
        ("absent", Rtype::TXT, Rcode::NXDOMAIN, 0, false),
        ("empty", Rtype::HTTPS, Rcode::NOERROR, 0, false),
        ("mismatch", Rtype::TXT, Rcode::NOERROR, 1, true),
        ("malformed", Rtype::A, Rcode::NOERROR, 1, true),
        ("owner", Rtype::A, Rcode::NOERROR, 1, true),
        ("family", Rtype::A, Rcode::NOERROR, 1, true),
        ("class", Rtype::AAAA, Rcode::NOERROR, 1, true),
        ("chain", Rtype::A, Rcode::NOERROR, 2, false),
        ("trailing", Rtype::A, Rcode::NOERROR, 1, true),
        ("opt", Rtype::A, Rcode::NOERROR, 1, true),
        ("truncated", Rtype::HTTPS, Rcode::NOERROR, 1, true),
        ("redirect", Rtype::HTTPS, Rcode::NOERROR, 1, true),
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
            (reply.header().rcode(), reply.header_counts().ancount()),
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
    // One flow can carry overlapping questions. A slow primary must not
    // block a different question or mix up its answer with the retry.
    let slow = question("timeout", Rtype::A);
    socket.send(&slow).await.unwrap();
    assert_eq!(calls.recv().await.unwrap(), "one.test:443 timeout.test");
    let mut fast = question("fast", Rtype::TXT);
    fast[1] += 1;
    socket.send(&fast).await.unwrap();
    for (q, expected) in [
        (&fast, "one.test:443 fast.test"),
        (&slow, "two.test:8443 timeout.test"),
    ] {
        let mut buf = [0; 512];
        let n = socket.recv(&mut buf).await.unwrap();
        let reply = Message::from_slice(&buf[..n]).unwrap();
        assert!(reply.is_answer(Message::from_slice(q).unwrap()));
        assert_eq!(reply.header_counts().ancount(), 1);
        assert_eq!(calls.try_recv().unwrap(), expected);
    }

    let mut tcp = TcpStream::connect(listen).await.unwrap();
    for (name, kind, count) in [("large", Rtype::TXT, 1), ("MaNy", Rtype::AAAA, 20)] {
        for (limit, truncated) in [(None, true), (Some(530u16), true), (Some(1232), false)] {
            let mut query = question(name, kind);
            if let Some(size) = limit {
                query[11] = 1;
                query.extend([0, 0, 41]);
                query.extend(size.to_be_bytes());
                query.extend([0, 0, 0x80, 0, 0, 0]); // EDNS DNSSEC OK
            }
            socket.send(&query).await.unwrap();
            let mut buf = [0; 2048];
            let n = socket.recv(&mut buf).await.unwrap();
            let reply = Message::from_slice(&buf[..n]).unwrap();
            assert!(reply.is_answer(Message::from_slice(&query).unwrap()));
            assert_eq!(reply.header().tc(), truncated);
            if kind == Rtype::AAAA || truncated {
                assert_eq!(reply.opt().map(|opt| opt.dnssec_ok()), limit.map(|_| true));
            }
            assert_eq!(
                reply.header_counts().ancount(),
                if truncated { 0 } else { count }
            );
            assert!(n <= usize::from(limit.unwrap_or(512)));
            if truncated {
                let full = tcp_query(&mut tcp, name, kind).await;
                let reply = Message::from_slice(&full).unwrap();
                assert!(!reply.header().tc());
                assert_eq!(reply.header_counts().ancount(), count);
                if kind == Rtype::TXT {
                    assert_eq!(full.len(), 940);
                }
            }
            if kind == Rtype::TXT {
                for _ in 0..=usize::from(truncated) {
                    assert_eq!(calls.try_recv().unwrap(), "one.test:443 large.test");
                }
            }
            assert!(
                calls.try_recv().is_err(),
                "pinned addresses must stay local"
            );
        }
    }
    for (name, kind) in [
        ("address", Rtype::A),
        ("text", Rtype::TXT),
        ("service", Rtype::HTTPS),
    ] {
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
    // Each new UDP source port creates a distinct long-lived flow in Xray.
    // Previously flow 65 stalled until one of the first 64 expired.
    let mut flows = Vec::new();
    for i in 0..=QUERY_LIMIT {
        let flow = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        flow.connect(listen).await.unwrap();
        let name = format!("flow{i}");
        let query = question(&name, Rtype::HTTPS);
        flow.send(&query).await.unwrap();
        let mut buf = [0; 512];
        let n = timeout(Duration::from_secs(3), flow.recv(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(Message::from_slice(&buf[..n])
            .unwrap()
            .is_answer(Message::from_slice(&query).unwrap()));
        assert_eq!(
            calls.try_recv().unwrap(),
            format!("one.test:443 {name}.test")
        );
        flows.push(flow);
    }
    drop(flows);
    // Idle clients on the other listener must not starve Xray's own lookups.
    let mut idle = Vec::new();
    for _ in 0..QUERY_LIMIT {
        idle.push(
            TcpStream::connect(("127.0.0.1", dns.config.internal_tcp_port))
                .await
                .unwrap(),
        );
    }
    let mut routed = TcpStream::connect(route).await.unwrap();
    routed.write_all(b"test").await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(4), calls.recv())
            .await
            .unwrap()
            .unwrap(),
        "one.test:443 route.test"
    );
    let mut reply = [0; 2];
    routed.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply, b"ok");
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
async fn readiness_requires_each_private_listener_without_dialing_the_portal() {
    use std::os::unix::net::UnixListener;
    let policy =
        serde_json::from_value(json!({"servers":["https://one.test/a","https://two.test/b"]}))
            .unwrap();
    let mut dns = Forwarder::bind(policy, None, &[], Client::builder)
        .await
        .unwrap();
    let first = UnixListener::bind(&dns.config.destinations[0].socket).unwrap();
    let path = dns.config.destinations[1].socket.clone();
    std::fs::write(&path, b"").unwrap();
    assert!(timeout(Duration::from_millis(60), dns.wait_ready())
        .await
        .is_err());
    std::fs::remove_file(&path).unwrap();
    let second = UnixListener::bind(path).unwrap();
    dns.wait_ready().await.unwrap();
    for socket in [first, second] {
        socket.set_nonblocking(true).unwrap();
        assert_eq!(
            socket.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

#[tokio::test]
async fn listener_exit_interrupts_readiness_and_route_commit() {
    let policy = serde_json::from_value(json!({"servers":["https://one.test/a"]})).unwrap();
    let mut dns = Forwarder::bind(policy, Some(&Pins::new()), &[], Client::builder)
        .await
        .unwrap();
    let _socket =
        std::os::unix::net::UnixListener::bind(&dns.config.destinations[0].socket).unwrap();
    let listener = dns.task.spawn(async {});
    while !listener.is_finished() {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        dns.wait_ready().await.unwrap_err().code,
        ErrorCode::DatapathUnavailable
    );

    let (exit, wait) = tokio::sync::oneshot::channel::<()>();
    dns.task.spawn(async move { wait.await.unwrap() });
    let mut dns = Some(dns);
    let commit = async {
        exit.send(()).unwrap();
        std::future::pending::<Result<(), ErrorBody>>().await
    };
    let error = timeout(Duration::from_secs(1), during_startup(&mut dns, commit))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::DatapathUnavailable);
}

#[tokio::test]
async fn untrusted_resolver_cannot_supply_an_answer() {
    let tls = test_server(rcgen::generate_simple_self_signed(vec!["one.test".into()]).unwrap());
    let policy = serde_json::from_value(json!({"servers":["https://one.test/dns-query"]})).unwrap();
    let dns = Forwarder::bind(policy, None, &[], Client::builder)
        .await
        .unwrap();
    let listener = tokio::net::UnixListener::bind(&dns.config.destinations[0].socket).unwrap();
    let reject = async {
        let (stream, _) = listener.accept().await.unwrap();
        assert!(tls.accept(stream).await.is_err());
    };
    let lookup = async {
        let mut stream = TcpStream::connect(("127.0.0.1", dns.config.internal_tcp_port))
            .await
            .unwrap();
        let reply = tcp_query(&mut stream, "untrusted", Rtype::A).await;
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

async fn tcp_query(stream: &mut TcpStream, name: &str, kind: Rtype) -> Vec<u8> {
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

async fn socks_request(addr: &str, host: &str) -> io::Result<[u8; 2]> {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(&[5, 1, 0]).await.unwrap();
    let mut greeting = [0; 2];
    stream.read_exact(&mut greeting).await.unwrap();
    assert_eq!(greeting, [5, 0]);
    let mut request = vec![5, 1, 0, 3, host.len() as u8];
    request.extend_from_slice(host.as_bytes());
    request.extend_from_slice(&443u16.to_be_bytes());
    stream.write_all(&request).await?;
    let mut reply = [0; 10];
    stream.read_exact(&mut reply).await?;
    assert_eq!(&reply[..2], &[5, 0]);
    stream.write_all(b"test").await?;
    let mut body = [0; 2];
    stream.read_exact(&mut body).await?;
    Ok(body)
}

#[tokio::test]
#[ignore = "requires bundled Xray"]
async fn switching_profiles_replaces_dns_and_disconnect_releases_it() {
    timeout(Duration::from_secs(30), switch_profiles())
        .await
        .unwrap();
}

async fn switch_profiles() {
    use tp_contract::model::Stage;
    use tp_contract::protocol::{Request, Response};
    let mut tasks = JoinSet::new();
    let (port, root, mut calls) = test_portal(&mut tasks).await;
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let config = crate::DaemonConfig {
        socket_path: dir.path().join("daemon.sock"),
        state_dir: dir.path().into(),
        subscription_file: dir.path().join("subscription.txt"),
        xray_bin: xray_bin(),
        log_level: LogLevel::Info,
        probe_url: "http://127.0.0.1:1/".into(),
    };
    let profile = |name: &str, server: &str, strategy: &str| {
        json!({
            "remarks":name,
            "outbounds":[{"protocol":"http","targetStrategy":strategy,"settings":{
                "servers":[{"address":"127.0.0.1","port":port}]
            }}],
            "dns":{"servers":[server]}
        })
    };
    let profiles = json!([
        profile("First", "https://one.test/dns-query?token=private", "AsIs"),
        profile(
            "Recursive",
            "https://one.test/dns-query?token=private",
            "AsIs"
        ),
        profile("Second", "https://two.test:8443/other?token=second", "AsIs"),
        profile(
            "IP",
            "https://192.0.2.53/dns-query?token=private",
            "ForceIP"
        ),
        profile(
            "Fallback",
            "https://192.0.2.53/dns-query?token=private",
            "AsIs"
        )
    ]);
    // Older builds saved combinations that new imports reject.
    let mut saved = tp_subs::parse(profiles.to_string()).unwrap().nodes;
    saved[1].outbound["targetStrategy"] = json!("ForceIP");
    saved[4].outbound["targetStrategy"] = json!("UseIP");
    crate::storage::write_json(&config.imported_nodes_path(), &saved).unwrap();
    let socks = crate::session::tests::socks_listen();
    tp_settings::save(
        &config.settings_path(),
        &tp_settings::Settings {
            socks_listen: socks.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut daemon =
        crate::Daemon::bootstrap_with_helper(config.clone(), &dir.path().join("helper"))
            .await
            .unwrap();
    Arc::get_mut(&mut daemon.shared).unwrap().doh_test_root = Some(root);
    let ids = daemon
        .shared
        .catalog
        .lock()
        .await
        .unique_nodes()
        .map(|n| n.id.clone())
        .collect::<Vec<_>>();
    let bound = daemon.bind().await.unwrap();
    let (stop, shutdown) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(bound.serve(shutdown));
    let client = tp_ipc::Client::connect(&config.socket_path, "test")
        .await
        .unwrap();
    let mode = RunMode::Proxy;
    let complete = async |request: Request| {
        let reply = client
            .submit(request)
            .await
            .unwrap()
            .next_reply()
            .await
            .unwrap();
        let Response::Status(status) = reply else {
            panic!("expected status")
        };
        status
    };
    let sockets = || {
        let data: Value =
            serde_json::from_slice(&std::fs::read(config.active_config_path()).unwrap()).unwrap();
        let socket = std::path::PathBuf::from(data["inbounds"][2]["listen"].as_str().unwrap());
        assert!(socket.exists());
        let addr: std::net::SocketAddr = data["dns"]["servers"][0]
            .as_str()
            .unwrap()
            .strip_prefix("tcp+local://")
            .unwrap()
            .parse()
            .unwrap();
        (socket, addr)
    };
    let mut check_resolver = async |host: &str, name: &str| {
        let (socket, addr) = sockets();
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let reply = tcp_query(&mut stream, name, Rtype::A).await;
        assert_eq!(
            Message::from_slice(&reply)
                .unwrap()
                .header_counts()
                .ancount(),
            1
        );
        assert_eq!(calls.try_recv().unwrap(), format!("{host} {name}.test"));
        (socket, addr)
    };
    let first = complete(Request::Connect {
        node_id: ids[0].clone(),
        mode,
    })
    .await;
    assert_eq!(first.stage, Stage::Connected);
    assert_eq!(first.node_id.as_ref(), Some(&ids[0]));
    let (old, old_addr) = check_resolver("one.test:443", "before").await;

    // A rejected switch must leave the working resolver and selection intact.
    let switch = |i: usize| Request::SwitchNode {
        node_id: ids[i].clone(),
        mode,
    };
    for index in [1, 4] {
        let error = client.request(switch(index)).await.unwrap_err();
        assert!(error.message.contains("targetStrategy"));
    }
    let saved = tp_settings::load(&config.settings_path()).unwrap();
    assert_eq!(saved.selected_node.as_ref(), Some(&ids[0]));
    assert_eq!(
        check_resolver("one.test:443", "preserved").await.1,
        old_addr
    );

    let second = complete(switch(2)).await;
    assert_eq!(second.stage, Stage::Connected);
    assert_eq!(second.node_id.as_ref(), Some(&ids[2]));
    let (socket, addr) = check_resolver("two.test:8443", "after").await;
    assert!(!old.exists());
    if addr != old_addr {
        assert!(TcpStream::connect(old_addr).await.is_err());
    }
    // AsIs delegates domain resolution to the portal. ForceIP resolves via
    // profile DNS before sending an IP through the same HTTP CONNECT portal.
    assert_eq!(&socks_request(&socks, "service.test").await.unwrap(), b"ok");
    assert_eq!(calls.try_recv().unwrap(), "CONNECT service.test:443");
    assert_eq!(complete(switch(3)).await.stage, Stage::Connected);
    assert!(!socket.exists());
    let (socket, addr) = sockets();
    assert_eq!(&socks_request(&socks, "service.test").await.unwrap(), b"ok");
    assert_eq!(calls.try_recv().unwrap(), "192.0.2.53:443 service.test");
    let mut event = calls.try_recv().unwrap();
    if event == "192.0.2.53:443 service.test" {
        event = calls.try_recv().unwrap();
    }
    assert_eq!(event, "CONNECT 192.0.2.7:443");
    // Neither SERVFAIL nor an unrelated address should produce a CONNECT.
    for name in ["unrelated.test", "fail.test"] {
        assert!(socks_request(&socks, name).await.is_err());
        let expected = format!("192.0.2.53:443 {name}");
        assert_eq!(calls.try_recv().unwrap(), expected);
        while let Ok(event) = calls.try_recv() {
            assert_eq!(event, expected);
        }
    }
    assert_eq!(
        complete(Request::Disconnect).await.stage,
        Stage::Disconnected
    );
    assert!(!socket.exists());
    assert!(TcpStream::connect(addr).await.is_err());
    drop(client);
    stop.send(()).unwrap();
    task.await.unwrap().unwrap();
}
