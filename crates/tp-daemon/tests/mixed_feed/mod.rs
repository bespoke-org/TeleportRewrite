//! A single subscription with 31 individual portals and six automatic groups.
use super::*;
use serde_json::Value;

const SS_METHOD: &str = "2022-blake3-aes-256-gcm";
const SS_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

#[derive(Default)]
struct Ports {
    vision: u16,
    xhttp: u16,
    ws: u16,
    hysteria: u16,
    shadowsocks: u16,
}

fn profiles(ports: &Ports, certificates: Value) -> Vec<Value> {
    let vless = |network: &str, port: u16, fingerprint: &str| {
        let mut outbound = profile("", UUID_1, port)["outbounds"][0].take();
        let mut stream = json!({"network":network, "security":"reality",
            "realitySettings":{"serverName":"server.test","fingerprint":fingerprint,
                "shortId":"abcd","publicKey":"Uw4mTN7wER_VmM82incilBTPZWpIAlswL3L2DPtle00"}});
        match network {
            "tcp" => {
                outbound["settings"]["vnext"][0]["users"][0]["flow"] = json!("xtls-rprx-vision")
            }
            "xhttp" => stream["xhttpSettings"] = json!({"mode":"stream-one","path":"/upload"}),
            "ws" => {
                stream = json!({"network":"ws","security":"tls","wsSettings":{"path":"/ws"},
                "tlsSettings":{"serverName":"server.test","fingerprint":fingerprint,"alpn":["http/1.1"],
                    "disableSystemRoot":true,"certificates":certificates}})
            }
            _ => unreachable!(),
        }
        outbound["streamSettings"] = stream;
        outbound
    };
    let vision = |i: usize| vless("tcp", ports.vision, ["chrome", "firefox"][i % 2]);
    let hysteria = json!({"tag":"proxy","protocol":"hysteria",
        "settings":{"version":2,"address":"127.0.0.1","port":ports.hysteria},
        "streamSettings":{"network":"hysteria","security":"tls","hysteriaSettings":{"version":2,"auth":"test-auth"},
            "tlsSettings":{"serverName":"server.test","alpn":["h3"],"disableSystemRoot":true,"certificates":certificates}}});
    let shadowsocks = json!({"tag":"proxy","protocol":"shadowsocks","settings":{"servers":[{
        "address":"127.0.0.1","port":ports.shadowsocks,"method":SS_METHOD,"password":SS_KEY,"uot":false
    }]}});
    let mut feed = Vec::new();
    for (name, count, outbound) in [
        ("Vision", 25, vision(0)),
        ("Hysteria", 4, hysteria),
        ("Shadowsocks", 2, shadowsocks),
    ] {
        for i in 0..count {
            feed.push(json!({"remarks":format!("{name} {i}"),"outbounds":[outbound]}));
        }
    }
    let xhttp = || vless("xhttp", ports.xhttp, "chrome");
    let ws = || vless("ws", ports.ws, "firefox");
    for (name, mut members) in [
        ("Large", (0..13).map(vision).collect()),
        ("East", vec![vision(0), vision(1)]),
        ("West", vec![vision(1), vision(0)]),
        ("Mixed", vec![vision(0), xhttp()]),
        ("XHTTP", vec![xhttp(), xhttp()]),
        ("WebSocket", vec![ws(), ws()]),
    ] {
        for (index, member) in members.iter_mut().enumerate() {
            member["tag"] = json!(format!("pool-{index}"));
        }
        feed.push(json!({"remarks":name,"outbounds":members,
            "routing":{"balancers":[{"tag":"auto","selector":["pool-"],"strategy":{"type":"roundRobin"}}],
                "rules":[{"type":"field","network":"tcp,udp","balancerTag":"auto"}]}}));
    }
    for entry in &mut feed {
        entry["dns"] = json!({"servers":["https://one.test/dns-query","https://two.test/dns-query"],"queryStrategy":"UseIP"});
        entry["outbounds"].as_array_mut().unwrap().extend([
            json!({"protocol":"freedom","tag":"direct"}),
            json!({"protocol":"blackhole","tag":"block"}),
            json!({"protocol":"dns","tag":"dns"}),
        ]);
    }
    feed
}

fn offline_feed() -> Vec<Value> {
    let mut feed = profiles(&Ports::default(), json!([]));
    // Give each member a distinct endpoint when we don't need a running upstream.
    let mut port = 18000;
    for entry in &mut feed {
        for outbound in entry["outbounds"].as_array_mut().unwrap() {
            let server = match outbound["protocol"].as_str().unwrap() {
                "vless" => &mut outbound["settings"]["vnext"][0],
                "hysteria" => &mut outbound["settings"],
                "shadowsocks" => &mut outbound["settings"]["servers"][0],
                _ => continue,
            };
            port += 1;
            server["port"] = json!(port);
        }
    }
    feed
}

fn proxies(profile: &Value) -> Vec<Value> {
    profile["outbounds"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| {
            !matches!(
                o["protocol"].as_str(),
                Some("freedom" | "blackhole" | "dns")
            )
        })
        .cloned()
        .collect()
}

fn check_catalog(dir: &Path, profiles: &[Value], nodes: &[NodeView]) {
    let saved: Value =
        serde_json::from_slice(&std::fs::read(dir.join("subscriptions.json")).unwrap()).unwrap();
    let records = saved[0]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 37);
    assert_eq!(records.len(), 37);
    assert_eq!(nodes.iter().filter(|n| n.protocol == "balancer").count(), 6);
    let mut counts = std::collections::BTreeMap::new();
    for ((record, node), input) in records.iter().zip(nodes).zip(profiles) {
        assert_eq!(record["id"], json!(node.id));
        assert_eq!(input["remarks"], node.name);
        assert_eq!(record["dns"], input["dns"]);
        let members = proxies(input);
        if members.len() == 1 {
            let mut expected = members[0].clone();
            expected.as_object_mut().unwrap().remove("tag");
            assert_eq!(record["outbound"], expected);
            assert_eq!(expected["protocol"], node.protocol);
        } else {
            assert_eq!(node.protocol, "balancer");
            assert_eq!(members.len(), if node.name == "Large" { 13 } else { 2 });
            assert_eq!(record["outbound"]["outbounds"], json!(members));
            assert_eq!(record["outbound"]["routing"], input["routing"]);
        }
        for member in &members {
            let stream = &member["streamSettings"];
            let kind = match (
                member["protocol"].as_str(),
                stream["network"].as_str(),
                stream["security"].as_str(),
            ) {
                (Some("vless"), Some("tcp"), Some("reality")) => {
                    assert_eq!(
                        member["settings"]["vnext"][0]["users"][0]["flow"],
                        "xtls-rprx-vision"
                    );
                    "vision"
                }
                (Some("vless"), Some("xhttp"), Some("reality")) => "xhttp",
                (Some("vless"), Some("ws"), Some("tls")) => "ws",
                (Some("hysteria"), Some("hysteria"), Some("tls")) => "hysteria",
                (Some("shadowsocks"), _, _) => {
                    let server = &member["settings"]["servers"][0];
                    assert_eq!(server["method"], "2022-blake3-aes-256-gcm");
                    assert_eq!(server["uot"], false);
                    "shadowsocks"
                }
                _ => panic!("unexpected transport in {}", node.name),
            };
            *counts.entry(kind).or_insert(0) += 1;
        }
    }
    assert_eq!(
        counts,
        [
            ("vision", 43),
            ("xhttp", 3),
            ("ws", 2),
            ("hysteria", 4),
            ("shadowsocks", 2)
        ]
        .into()
    );
}

#[tokio::test]
async fn refresh_and_restart() {
    let harness = ControlHarness::start("mixed", None).await;
    let (nodes, subscriptions, selected) = refresh(&harness, offline_feed()).await;
    let restarted = ControlHarness::start_in(harness.stop().await).await;
    assert_eq!(list_nodes(&restarted.client).await, nodes);
    assert_eq!(list_subscriptions(&restarted.client).await, subscriptions);
    assert!(
        matches!(restarted.client.request(Request::GetSettings).await.unwrap(),
        Response::Settings(settings) if settings.selected_node == Some(selected))
    );
    restarted.shutdown().await;
}

async fn refresh(
    harness: &ControlHarness,
    mut feed: Vec<Value>,
) -> (Vec<NodeView>, Vec<SubscriptionView>, NodeId) {
    let initial = serde_json::to_string(&feed).unwrap();
    let mut partial = feed.clone();
    partial.reverse();
    let invalid = json!({"remarks":"private-marker","outbounds":[{"protocol":"unsupported"}]});
    partial.insert(1, invalid.clone());
    partial.push(invalid);
    let partial = serde_json::to_string(&partial).unwrap();
    let (origin, _) = subscription_responses(move |i| {
        let body = match i {
            0 => &initial,
            1 => &partial,
            _ => "[null]",
        };
        format!("200 OK\r\nProfile-Title: Mixed\r\nSubscription-Userinfo: upload=0; download={i}; total=1000\r\n\r\n{body}")
    });
    let client = &harness.client;
    let id = add_subscription(client, &format!("http://{origin}/feed")).await;
    let mut nodes = list_nodes(client).await;
    check_catalog(&harness.dir, &feed, &nodes);
    let selected = nodes.iter().find(|n| n.name == "Large").unwrap().id.clone();
    client.request(select_node(&selected)).await.unwrap();
    let refresh = || Request::RefreshSubscription { id: id.clone() };
    let Response::Ok {
        warning: Some(warning),
    } = client.request(refresh()).await.unwrap()
    else {
        panic!("missing skipped positions")
    };
    assert!(warning.contains("[2, 39]") && !warning.contains("private-marker"));
    feed.reverse();
    nodes.reverse();
    assert_eq!(list_nodes(client).await, nodes);
    check_catalog(&harness.dir, &feed, &nodes);
    let subscriptions = list_subscriptions(client).await;
    assert_eq!(subscriptions[0].profile_title.as_deref(), Some("Mixed"));
    assert_eq!(subscriptions[0].usage.as_ref().unwrap().used_bytes, Some(1));
    let path = harness.dir.join("subscriptions.json");
    let before = std::fs::read(&path).unwrap();
    client.request(refresh()).await.unwrap_err();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(list_nodes(client).await, nodes);
    assert_eq!(list_subscriptions(client).await, subscriptions);

    (nodes, subscriptions, selected)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires Xray, run just test-xray"]
async fn probe_and_switch() {
    let (origin, http) = start_origin().await;
    let dir = temp_dir("mixed-proxy");
    let cert = test_certificate();
    // Keep distinct ports reserved until Xray takes over the listeners.
    let listeners = std::array::from_fn(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap());
    let tcp = listeners.each_ref().map(|l| l.local_addr().unwrap().port());
    let [vision, xhttp, ws, shadowsocks, target] = tcp;
    let udp = loop {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        if !tcp.contains(&socket.local_addr().unwrap().port()) {
            break socket;
        }
    };
    let ports = Ports {
        vision,
        xhttp,
        ws,
        shadowsocks,
        hysteria: udp.local_addr().unwrap().port(),
    };
    let reality = json!({"target":format!("127.0.0.1:{target}"),"serverNames":["server.test"],
        "shortIds":["abcd"],"privateKey":"aEOW_fFN3IQa5ncI_KvGEA2H3vHD2g5hlzb9tNsColE"});
    let inbound = |port: u16, stream: Value| {
        let mut user = json!({"id":UUID_1});
        if port == ports.vision {
            user["flow"] = json!("xtls-rprx-vision");
        }
        json!({"listen":"127.0.0.1","port":port,"protocol":"vless",
            "settings":{"clients":[user],"decryption":"none"},"streamSettings":stream})
    };
    // Port 1 is the common probe target. For data transfers each inbound accepts only
    // its own port, so a switch that keeps using the old transport cannot pass.
    let mut config = json!({
        "inbounds":[
            inbound(target,json!({"network":"tcp","security":"tls","tlsSettings":{"certificates":[cert],"alpn":["h2"]}})),
            inbound(ports.vision,json!({"network":"tcp","security":"reality","realitySettings":reality})),
            inbound(ports.xhttp,json!({"network":"xhttp","xhttpSettings":{"path":"/upload","mode":"stream-one"},
                "security":"reality","realitySettings":reality})),
            inbound(ports.ws,json!({"network":"ws","wsSettings":{"path":"/ws"},"security":"tls",
                "tlsSettings":{"certificates":[cert],"alpn":["http/1.1"]}})),
            {"listen":"127.0.0.1","port":ports.hysteria,"protocol":"hysteria",
             "settings":{"version":2,"users":[{"auth":"test-auth"}]},
             "streamSettings":{"network":"hysteria","security":"tls","tlsSettings":{"certificates":[cert],"alpn":["h3"]},
                "hysteriaSettings":{"version":2}}},
            {"listen":"127.0.0.1","port":ports.shadowsocks,"protocol":"shadowsocks",
                "settings":{"method":SS_METHOD,"password":SS_KEY,"network":"tcp"}}
        ],
        "routing":{"rules":[]},
        "outbounds":[{"protocol":"blackhole"},{"protocol":"freedom","tag":"origin","settings":{"redirect":origin.to_string(),
            "finalRules":[{"action":"allow","ip":["127.0.0.1"],"port":origin.port()}]}}]
    });
    for i in 1..config["inbounds"].as_array().unwrap().len() {
        let port = config["inbounds"][i]["port"].clone();
        let tag = format!("transport-{i}");
        config["inbounds"][i]["tag"] = json!(tag);
        config["routing"]["rules"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "type":"field","inboundTag":[tag],"port":format!("1,{port}"),"outboundTag":"origin"
            }));
    }
    drop((listeners, udp));
    let server = start_server(
        &dir,
        config,
        ports.vision,
        &[target, ports.xhttp, ports.ws, ports.shadowsocks],
    )
    .await;
    let feed = profiles(
        &ports,
        json!([{"usage":"verify","certificate":cert["certificate"]}]),
    );
    let initial = ControlHarness::start_in(dir).await;
    let (nodes, _, _) = refresh(&initial, feed).await;
    let harness = ControlHarness::start_with_core(
        initial.stop().await,
        xray_bin(),
        "http://127.0.0.1:1/generate_204".into(),
    )
    .await;
    let client = &harness.client;
    assert_eq!(list_nodes(client).await, nodes);
    let mut events = client.events();
    client
        .request(Request::ProbeNodes {
            node_ids: nodes.iter().map(|n| n.id.clone()).collect(),
        })
        .await
        .unwrap();
    let results = wait_for_probes(&mut events, nodes.len(), PROBE_DEADLINE).await;
    for node in &nodes {
        let sample = results.iter().find(|r| r.node_id == node.id).unwrap();
        assert!(sample.ttfb_ms.is_some(), "{}: {sample:?}", node.name);
    }
    // Choose the listener pair after the probe connections have used their ephemeral ports.
    let socks: SocketAddr = ([127, 0, 0, 1], free_port_pair()).into();
    client
        .request(Request::PatchSettings {
            patch: SettingsPatch {
                socks_listen: Some(socks.to_string()),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    for (step, (name, port)) in [
        ("Large", ports.vision),
        ("Hysteria 0", ports.hysteria),
        ("Shadowsocks 0", ports.shadowsocks),
        ("Vision 0", ports.vision),
        ("XHTTP", ports.xhttp),
        ("WebSocket", ports.ws),
    ]
    .into_iter()
    .enumerate()
    {
        let node_id = &nodes.iter().find(|n| n.name == name).unwrap().id;
        let request = if step == 0 {
            Request::Connect {
                node_id: node_id.clone(),
                mode: RunMode::Proxy,
            }
        } else {
            Request::SwitchNode {
                node_id: node_id.clone(),
                mode: RunMode::Proxy,
            }
        };
        client.request(request).await.unwrap();
        wait_for_state(
            &mut events,
            name,
            |v| v.stage == Stage::Connected && v.node_id.as_ref() == Some(node_id),
            CONNECT_DEADLINE,
        )
        .await;
        let body = tokio::time::timeout(
            CONNECT_DEADLINE,
            socks5_get(socks, "127.0.0.1", port, "/data"),
        )
        .await
        .unwrap();
        assert_eq!(body, expected_payload());
    }
    client.request(Request::Disconnect).await.unwrap();
    wait_for_stage(&mut events, Stage::Disconnected, STOP_DEADLINE).await;
    server.stop().await.unwrap();
    harness.shutdown().await;
    http.abort();
}

#[tokio::test]
#[ignore = "requires Xray, run just test-xray"]
async fn generated_configs() {
    use tp_xrayconf::{
        ConfigInputs, DohDestination, OutboundSpec, ProfileDns, RelayPorts, SessionDns,
        TunConfigInputs,
    };
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let path = temp.path().join("config.json");
    let feed = offline_feed();
    let parsed = tp_subs::parse(serde_json::to_vec(&feed).unwrap()).unwrap();
    assert_eq!(parsed.warning, None);
    assert_eq!(parsed.nodes.len(), 37);
    for (node, input) in parsed.nodes.into_iter().zip(feed) {
        let mut expected = proxies(&input);
        if expected.len() == 1 {
            expected[0]["tag"] = json!(tp_xrayconf::node_tag(&node.id));
        }
        for member in &mut expected {
            member["streamSettings"]["sockopt"]["domainStrategy"] = json!("ForceIP");
        }
        let selected = OutboundSpec {
            node_id: node.id,
            outbound: node.outbound,
            sniffing: node.sniffing,
            tcp_rules: Vec::new(),
        };
        let destinations = node
            .dns
            .unwrap()
            .into_servers()
            .into_iter()
            .enumerate()
            .map(|(i, url)| DohDestination {
                socket: temp.path().join(i.to_string()),
                host: url.host_str().unwrap().into(),
                port: 443,
            })
            .collect();
        let mut dns = SessionDns {
            pins: Default::default(),
            profile: Some(ProfileDns {
                internal_tcp_port: 19001,
                relay: None,
                destinations,
            }),
        };
        let api_listen = "127.0.0.1:1091".parse().unwrap();
        let proxy = tp_xrayconf::generate(&ConfigInputs {
            selected: selected.clone(),
            dns: dns.clone(),
            listen_socks: "127.0.0.1:1090".parse().unwrap(),
            api_listen,
            log_level: LogLevel::Info,
        })
        .unwrap();
        dns.profile.as_mut().unwrap().relay = Some(RelayPorts {
            udp: 19002,
            tcp: 19003,
        });
        let tun = tp_xrayconf::generate_tun(&TunConfigInputs {
            selected,
            dns,
            api_listen,
            log_level: LogLevel::Info,
            addresses: vec!["198.18.0.1/15".into()],
            gateway: "198.18.0.1".into(),
            mtu: 1420,
            dns_server_addr: [1, 1, 1, 1].into(),
            dns_upstream: [1, 1, 1, 1].into(),
            physical_interface: "en0".into(),
        })
        .unwrap();
        for (mode, config) in [("proxy", proxy), ("tun", tun)] {
            let generated: Value = serde_json::from_str(&config).unwrap();
            assert_eq!(proxies(&generated), expected, "{} {mode}", node.name);
            std::fs::write(&path, config).unwrap();
            tp_xray::validate_config(&xray_bin(), &path)
                .await
                .unwrap_or_else(|e| panic!("{} {mode}: {e:?}", node.name));
        }
    }
}
