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

use tp_contract::model::{LogLevel, NodeId};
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
fn node_from_link(link: &str) -> (NodeId, serde_json::Value) {
    let nodes = tp_subs::parse_links(link).expect("parse test link");
    (nodes[0].id.clone(), nodes[0].outbound.clone())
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
    let (id, outbound) = node_from_link(
        "vless://11111111-1111-1111-1111-111111111111@127.0.0.1:17443?encryption=none&security=none&type=tcp#E2E",
    );
    let inputs = ConfigInputs {
        listen_socks: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 17580),
        api_listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 17581),
        selected: OutboundSpec {
            node_id: id,
            outbound,
        },
        log_level: LogLevel::Info,
    };
    let config = generate(&inputs).expect("generate configuration");
    assert_xray_accepts(&config, "proxy");
}

/// Probe instance with separate SOCKS inbounds and corresponding outbounds.
#[test]
#[ignore = "requires Xray, run just test-xray"]
fn real_xray_accepts_the_probe_config() {
    let (id_a, outbound_a) = node_from_link(
        "vless://11111111-1111-1111-1111-111111111111@127.0.0.1:17443?encryption=none&security=none#A",
    );
    let (id_b, outbound_b) =
        node_from_link("trojan://password@127.0.0.1:17444?security=none&type=tcp#B");
    let specs = vec![
        OutboundSpec {
            node_id: id_a,
            outbound: outbound_a,
        },
        OutboundSpec {
            node_id: id_b,
            outbound: outbound_b,
        },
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
    let (id, outbound) = node_from_link(
        "vless://11111111-1111-1111-1111-111111111111@127.0.0.1:17445?encryption=none&security=reality&sni=www.microsoft.com&fp=chrome&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=0123456789abcdef&type=grpc&serviceName=grpcsvc#REALITY",
    );
    let inputs = ConfigInputs {
        listen_socks: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 17582),
        api_listen: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 17583),
        selected: OutboundSpec {
            node_id: id,
            outbound,
        },
        log_level: LogLevel::Debug,
    };
    assert_xray_accepts(
        &generate(&inputs).expect("generate configuration"),
        "reality-grpc",
    );
}
