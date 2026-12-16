//! Validate generate() output with a real Xray executable using run -test -c.
//!
//! Unit tests can assert the expected JSON shape without proving that Xray accepts it. Run the core to
//! catch field names or configurations it rejects.
//!
//! Find Xray via TP_XRAY_BIN, the legacy XRAY_BIN, or PATH. If missing, fail rather than silently skipping
//! validation.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;

use tp_contract::model::LogLevel;
use tp_xrayconf::{generate, generate_probe, ConfigInputs, OutboundSpec};

fn xray_bin() -> PathBuf {
    for key in ["TP_XRAY_BIN", "XRAY_BIN"] {
        if let Ok(path) = std::env::var(key) {
            return PathBuf::from(path);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("xray");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    panic!(
        "This test requires the Xray executable to validate generated configs with xray run -test -c. Set TP_XRAY_BIN or add xray to PATH."
    );
}

/// Use tp-subs to parse an actual link, exercising the production outbound representation.
fn node_from_link(link: &str) -> OutboundSpec {
    let node = tp_subs::parse_links(link).unwrap().remove(0);
    OutboundSpec {
        node_id: node.id,
        outbound: node.outbound,
        sniffing: node.sniffing,
    }
}

fn assert_xray_accepts(config: &str, label: &str) {
    // xray_bin() returns a real path or panics with setup instructions; no extra existence check is needed.
    let bin = xray_bin();

    let path =
        std::env::temp_dir().join(format!("tp-xrayconf-{}-{label}.json", std::process::id()));
    std::fs::write(&path, config).expect("write temporary configuration");

    let output = Command::new(&bin)
        .arg("run")
        .arg("-test")
        .arg("-c")
        .arg(&path)
        .output()
        .expect("execute xray");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "xray run -test rejected the generated configuration ({label}, exit code {:?})\nconfiguration file: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status.code(),
        path.display()
    );
    eprintln!("[{label}] xray -test passed: {}", stdout.trim());
    let _ = std::fs::remove_file(&path);
}

/// Main instance: SOCKS, API, VLESS node and direct.
#[test]
#[ignore = "requires Xray, run just test-xray"]
fn real_xray_accepts_the_proxy_config() {
    let selected = node_from_link(
        "vless://11111111-1111-1111-1111-111111111111@127.0.0.1:17443?encryption=none&security=none&type=tcp#E2E",
    );
    let inputs = ConfigInputs {
        listen_socks: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 17580),
        api_listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 17581),
        selected,
        log_level: LogLevel::Info,
    };
    let config = generate(&inputs).expect("generate configuration");
    assert_xray_accepts(&config, "proxy");
}

/// Probe instance with separate SOCKS inbounds and corresponding outbounds.
#[test]
#[ignore = "requires Xray, run just test-xray"]
fn real_xray_accepts_the_probe_config() {
    let specs = [
        node_from_link("vless://11111111-1111-1111-1111-111111111111@127.0.0.1:17443?encryption=none&security=none#A"),
        node_from_link("trojan://password@127.0.0.1:17444?security=none&type=tcp#B"),
    ];
    let (config, ports) =
        generate_probe(&specs, 17600, Some("lo0")).expect("generate probe configuration");
    assert_eq!(ports, vec![17600, 17601]);
    assert_xray_accepts(&config, "probe");
}

/// A REALITY/gRPC node exercises a combination prone to field-name mistakes.
#[test]
#[ignore = "requires Xray, run just test-xray"]
fn real_xray_accepts_a_reality_grpc_node() {
    let selected = node_from_link(
        "vless://11111111-1111-1111-1111-111111111111@127.0.0.1:17445?encryption=none&security=reality&sni=www.microsoft.com&fp=chrome&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=0123456789abcdef&type=grpc&serviceName=grpcsvc#REALITY",
    );
    let inputs = ConfigInputs {
        listen_socks: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 17582),
        api_listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 17583),
        selected,
        log_level: LogLevel::Debug,
    };
    assert_xray_accepts(
        &generate(&inputs).expect("generate configuration"),
        "reality-grpc",
    );
}

fn group(index: usize, count: usize) -> serde_json::Value {
    use serde_json::json;
    let mut members = (0..count)
        .map(|i| {
            json!({
                "protocol":"vless", "tag":format!("pool-{i}"),
                "settings":{"vnext":[{"address":format!("s{i}.example.test"),"port":443,
                    "users":[{"id":"11111111-1111-4111-8111-111111111111","encryption":"none"}]}]},
                "streamSettings":{"network":"tcp"}
            })
        })
        .collect::<Vec<_>>();
    if count == 2 {
        members[1]["streamSettings"] = if index.is_multiple_of(2) {
            json!({"network":"xhttp","security":"reality",
                "realitySettings":{"fingerprint":"chrome","serverName":"server.test",
                    "publicKey":"Uw4mTN7wER_VmM82incilBTPZWpIAlswL3L2DPtle00","shortId":"abcd"},
                "xhttpSettings":{"path":"/upload","host":"cdn.test","mode":"stream-one",
                    "extra":{"xPaddingBytes":"50-150","xmux":{"maxConcurrency":"4-8",
                        "maxConnections":0,"cMaxReuseTimes":0,"hKeepAlivePeriod":0,
                        "hMaxReusableSecs":"60-120"}}}})
        } else {
            members[1]["mux"] = json!({"enabled":true,"concurrency":8,"xudpConcurrency":16,"xudpProxyUDP443":"reject"});
            json!({"network":"ws","wsSettings":{"path":"/ws","host":"cdn.example.test"},
                "security":"tls","tlsSettings":{"serverName":"cdn.example.test","fingerprint":"chrome",
                    "alpn":["http/1.1"],"verifyPeerCertByName":"server.test"},
                "finalmask":{"tcp":[{"type":"fragment","settings":{"packets":"tlshello",
                    "length":"10-20","delay":0}}]}})
        };
    }
    members.push(json!({"tag":"direct","protocol":"freedom"}));
    json!({
        "remarks":format!("Group {index}"), "outbounds":members,
        "log":{"loglevel":"debug"},
        "inbounds":[{"protocol":"socks", "listen":"0.0.0.0", "port":5555, "tag":"api",
            "settings":{"auth":"password","udp":false,"userLevel":7},
            "sniffing":{"enabled":true,"destOverride":["http","tls"],"routeOnly":index.is_multiple_of(2)}
        }, {"protocol":"http","listen":"::","port":8888}],
        "routing":{"rules":[
            {"type":"field","domain":["domain:example.test"],"outboundTag":"direct"},
            {"type":"field","network":"tcp,udp","balancerTag":"auto"}
        ],"balancers":[{"tag":"auto","selector":["pool-"],"fallbackTag":"pool-1",
            "strategy":{"type":"leastLoad","settings":{
                "maxRTT":"3s","expected":1,"baselines":["200ms","700ms"],"tolerance":0.2,
                "costs":[{"regexp":true,"match":"^pool-[12]$","value":4},{"match":"pool-0","value":1}]
            }}
        }]},
        "burstObservatory":{"subjectSelector":["pool-"],"pingConfig":{
            "destination":format!("https://probe-{index}.example.test/health"),
            "connectivity":"https://check.example.test/","timeout":"4s","interval":"3m","sampling":2
        }}
    })
}

#[test]
fn groups_keep_local_tags_weights_and_transports_in_every_mode() {
    use serde_json::{json, Value};
    let profiles: Vec<_> = (0..6)
        .map(|i| group(i, if i == 0 { 13 } else { 2 }))
        .collect();
    let parsed = tp_subs::parse(json!(profiles).to_string()).unwrap();
    assert_eq!(parsed.warning, None);
    assert_eq!(parsed.nodes.len(), 6);
    for (node, profile) in parsed.nodes.into_iter().zip(profiles) {
        // The saved fragment can be imported again without splitting the group.
        let mut saved = node.outbound.clone();
        saved["remarks"] = json!(node.name);
        saved["inbounds"] = profile["inbounds"].clone();
        assert_eq!(
            tp_subs::parse(saved.to_string()).unwrap().nodes,
            std::slice::from_ref(&node)
        );
        let selected = OutboundSpec {
            node_id: node.id,
            outbound: node.outbound,
            sniffing: node.sniffing,
        };
        assert_eq!(
            selected.outbound["burstObservatory"],
            profile["burstObservatory"]
        );
        let mut observer = profile["burstObservatory"].clone();
        observer["pingConfig"]["connectivity"] = json!("");
        let input = ConfigInputs {
            selected: selected.clone(),
            listen_socks: "127.0.0.1:1090".parse().unwrap(),
            api_listen: "127.0.0.1:1091".parse().unwrap(),
            log_level: LogLevel::Info,
        };
        let proxy: Value = serde_json::from_str(&generate(&input).unwrap()).unwrap();
        let tun: Value = serde_json::from_str(
            &tp_xrayconf::generate_tun(&tp_xrayconf::TunConfigInputs {
                api_listen: input.api_listen,
                selected: selected.clone(),
                proxy_dns: [(
                    "s0.example.test".to_owned(),
                    vec!["192.0.2.1".parse().unwrap()],
                )]
                .into(),
                log_level: input.log_level,
                addresses: vec!["198.18.0.1/15".into()],
                gateway: "198.18.0.1".into(),
                mtu: 1420,
                dns_server_addr: "1.1.1.1".into(),
                physical_interface: "en0".into(),
            })
            .unwrap(),
        )
        .unwrap();
        let (probe, _) =
            generate_probe(std::slice::from_ref(&selected), 19000, Some("lo0")).unwrap();
        let probe: Value = serde_json::from_str(&probe).unwrap();
        let socks = &proxy["inbounds"][0];
        assert_eq!(socks["listen"], "127.0.0.1");
        assert_eq!(socks["port"], 1090);
        assert_eq!(
            socks["settings"],
            json!({"auth":"noauth","udp":true,"userLevel":0})
        );
        assert!(probe["inbounds"][0].get("sniffing").is_none());
        for (config, inbound) in [(&proxy, "socks"), (&tun, "tun-in"), (&probe, "socks-0")] {
            assert_eq!(
                config["routing"]["balancers"],
                profile["routing"]["balancers"]
            );
            let rules = config["routing"]["rules"].as_array().unwrap();
            assert_eq!(rules.last().unwrap()["balancerTag"], "auto");
            assert_eq!(rules.last().unwrap()["inboundTag"], json!([inbound]));
            if inbound != "socks-0" {
                let inbounds = config["inbounds"].as_array().unwrap();
                assert_eq!(inbounds.len(), 2);
                assert_eq!(inbounds[0]["sniffing"], profile["inbounds"][0]["sniffing"]);
                assert_eq!(inbounds[1]["listen"], "127.0.0.1");
                assert_eq!(inbounds[1]["port"], 1091);
                assert!(inbounds[1].get("sniffing").is_none());
                assert_eq!(config["log"]["loglevel"], "info");
                assert_eq!(rules.len(), 2);
                assert_eq!(rules[0]["outboundTag"], "api");
            }
            assert_eq!(config["burstObservatory"], observer);
            let members = profile["outbounds"].as_array().unwrap();
            assert_eq!(config["outbounds"].as_array().unwrap().len(), members.len());
            for (i, member) in members[..members.len() - 1].iter().enumerate() {
                let mut expected = member.clone();
                if inbound == "socks-0" {
                    expected["streamSettings"]["sockopt"]["interface"] = json!("lo0");
                } else if inbound == "tun-in" {
                    expected["streamSettings"]["sockopt"]["domainStrategy"] = json!("ForceIP");
                }
                assert_eq!(config["outbounds"][i], expected);
            }
        }
    }
}

#[test]
#[ignore = "requires Xray, run just test-xray"]
fn real_xray_accepts_balancer_strategies() {
    for (index, strategy) in ["leastLoad", "leastPing", "roundRobin", "random"]
        .iter()
        .enumerate()
    {
        let mut profile = group(index, if index == 0 { 13 } else { 2 });
        profile["routing"]["balancers"][0]["strategy"]["type"] = serde_json::json!(strategy);
        let node = tp_subs::parse(profile.to_string()).unwrap().nodes.remove(0);
        let config = generate(&ConfigInputs {
            selected: OutboundSpec {
                node_id: node.id,
                outbound: node.outbound,
                sniffing: node.sniffing,
            },
            listen_socks: "127.0.0.1:1090".parse().unwrap(),
            api_listen: "127.0.0.1:1091".parse().unwrap(),
            log_level: LogLevel::Info,
        })
        .unwrap();
        assert_xray_accepts(&config, strategy);
    }
}

#[test]
fn unsupported_groups_never_expose_their_members() {
    use serde_json::json;
    for (pointer, value) in [
        ("/routing/rules/1/network", json!("tcp")),
        ("/routing/rules/1/balancerTag", json!("absent")),
        ("/routing/balancers/0/selector", json!(["direct"])),
        ("/routing/balancers/0/selector", json!(["missing"])),
        ("/routing/balancers/0/fallbackTag", json!("direct")),
        ("/routing/balancers/0/fallbackTag", json!("missing")),
        ("/routing/balancers/0/strategy/type", json!("unknown")),
        ("/burstObservatory/subjectSelector", json!(["api"])),
        ("/burstObservatory", json!(null)),
        ("/outbounds/0/tag", json!("pool-1")),
        (
            "/outbounds/1/streamSettings",
            json!({"Sockopt":{"DialerProxy":"direct"}}),
        ),
        (
            "/outbounds/1/streamSettings",
            json!({"xhttpSettings":{"extra":{"downloadSettings":{}}}}),
        ),
        (
            "/outbounds/0/settings",
            json!({"vnext":[{"address":"one.test","port":80}],"address":"other.test"}),
        ),
        (
            "/outbounds/0/settings/vnext/0",
            json!({"address":"one.test","Address":"two.test","port":80}),
        ),
        ("/outbounds/1/protocol", json!("unsupported")),
        (
            "/outbounds/1/streamSettings",
            json!({"sockopt":{"dialerProxy":"direct"}}),
        ),
    ] {
        let mut invalid = group(1, 2);
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert!(tp_subs::parse(invalid.to_string()).is_err(), "{pointer}");
        let parsed = tp_subs::parse(json!([invalid, group(2, 2)]).to_string()).unwrap();
        assert_eq!(parsed.nodes.len(), 1);
        assert_eq!(parsed.nodes[0].name, "Group 2");
        assert!(parsed.warning.unwrap().contains("[1]"));
    }
}
