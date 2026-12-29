//! Regression checks for wire representations.
//!
//! A prior Nodes(Vec<NodeView>) response compiled successfully but its internally tagged sequence failed to
//! serialize at runtime:
//!  (`cannot serialize tagged newtype variant ... containing a sequence`).
//! Only serializing an actual frame catches this failure.
//!
//! Round-trip every variant through JSON, Frame and JSON again to catch changes or serialization failures.
//!
//! These examples also make wire field renames visible in diffs.

use tp_contract::protocol::Frame;
use tp_contract::PROTOCOL_VERSION;

/// Round-trip JSON through Frame and back, preserving the precise shape.
fn round_trip(wire: &str) {
    let frame: Frame = serde_json::from_str(wire)
        .unwrap_or_else(|e| panic!("Failed to deserialize: {e}\n  wire: {wire}"));
    let back = serde_json::to_value(&frame)
        .unwrap_or_else(|e| panic!("Failed to serialize: {e}\n  wire: {wire}"));
    let original: serde_json::Value =
        serde_json::from_str(wire).expect("wire fixture must be valid JSON");
    assert_eq!(
        back, original,
        "round trip changed the shape\n  original: {wire}"
    );
}

#[test]
fn request_shapes() {
    for wire in [
        r#"{"kind":"request","id":1,"request":{"op":"hello","client_version":"1.0.0","protocol_version":19}}"#,
        r#"{"kind":"request","id":1,"request":{"op":"hello","client_version":"1.0.0","protocol_version":19,"diagnostics":true}}"#,
        r#"{"kind":"request","id":2,"request":{"op":"subscribe","topics":["state","log","probe","notice"]}}"#,
        r#"{"kind":"request","id":3,"request":{"op":"status"}}"#,
        r#"{"kind":"request","id":4,"request":{"op":"connect","node_id":"n1","mode":"proxy"}}"#,
        r#"{"kind":"request","id":5,"request":{"op":"disconnect"}}"#,
        r#"{"kind":"request","id":6,"request":{"op":"switch_node","node_id":"n2","mode":"tun"}}"#,
        r#"{"kind":"request","id":7,"request":{"op":"list_nodes"}}"#,
        r#"{"kind":"request","id":19,"request":{"op":"cached_probes","node_ids":["n1"]}}"#,
        r#"{"kind":"request","id":8,"request":{"op":"probe_nodes","node_ids":["n1","n2"]}}"#,
        r#"{"kind":"request","id":9,"request":{"op":"get_settings"}}"#,
        r#"{"kind":"request","id":10,"request":{"op":"patch_settings","patch":{"log_level":"debug"}}}"#,
        r#"{"kind":"request","id":11,"request":{"op":"list_subscriptions"}}"#,
        r#"{"kind":"request","id":11,"request":{"op":"list_subscriptions","summary":true}}"#,
        r#"{"kind":"request","id":12,"request":{"op":"add_subscription","url":"http://localhost:9/sub"}}"#,
        r#"{"kind":"request","id":29,"request":{"op":"import_legacy_portal","payload":"link"}}"#,
        r#"{"kind":"request","id":28,"request":{"op":"import_subscription_if_missing","url":"https://example.invalid/feed"}}"#,
        r#"{"kind":"request","id":30,"request":{"op":"import_link_if_missing","kind":"portal","link":"link"}}"#,
        r#"{"kind":"request","id":30,"request":{"op":"import_link_if_missing","kind":"subscription","link":"https://example.invalid/feed"}}"#,
        r#"{"kind":"request","id":13,"request":{"op":"refresh_subscription","id":"s1"}}"#,
        r#"{"kind":"request","id":14,"request":{"op":"tail_logs","lines":200}}"#,
        r#"{"kind":"request","id":15,"request":{"op":"delete_node","node_id":"n1"}}"#,
        r#"{"kind":"request","id":16,"request":{"op":"delete_subscription","id":"sub-2"}}"#,
        r#"{"kind":"request","id":17,"request":{"op":"list_nodes","source":{"kind":"manual"}}}"#,
        r#"{"kind":"request","id":18,"request":{"op":"list_nodes","source":{"kind":"subscription","id":"sub-2"}}}"#,
        r#"{"kind":"request","id":20,"request":{"op":"share_link","target":{"kind":"portal","id":"n1"}}}"#,
        r#"{"kind":"request","id":30,"request":{"op":"add_local_rule","rule":{"kind":"geoip","target":"private","route":"block"}}}"#,
        r#"{"kind":"request","id":22,"request":{"op":"get_routing"}}"#,
        r#"{"kind":"request","id":23,"request":{"op":"set_routing_source","source":{"id":"s1","fetched_at_ms":123,"policy":2}}}"#,
        r#"{"kind":"request","id":24,"request":{"op":"set_routing_source","source":null}}"#,
        r#"{"kind":"request","id":25,"request":{"op":"list_provider_rules","source":{"id":"s1","fetched_at_ms":123,"policy":1},"offset":0}}"#,
        r#"{"kind":"request","id":26,"request":{"op":"add_local_rule","rule":{"target":"a.test","kind":"subdomains","route":"direct"}}}"#,
        r#"{"kind":"request","id":27,"request":{"op":"remove_local_rules","rules":[{"target":"a.test","kind":"subdomains","route":"direct"},{"target":"private","kind":"geoip","route":"block"}]}}"#,
        r#"{"kind":"request","id":28,"request":{"op":"check_domain","domain":"a.test","mode":"tun"}}"#,
        r#"{"kind":"request","id":21,"request":{"op":"share_link","target":{"kind":"subscription","id":"s1"}}}"#,
        r#"{"kind":"response","id":22,"outcome":{"status":"ok","response":{"result":"routing","sources":[{"source":{"id":"s1","fetched_at_ms":123,"policy":2},"portal":null,"selected":true}],"local_rules":[]}}}"#,
        r#"{"kind":"response","id":22,"outcome":{"status":"ok","response":{"result":"routing","sources":[],"local_rules":[],"unconfirmed":true}}}"#,
        r#"{"kind":"response","id":25,"outcome":{"status":"ok","response":{"result":"provider_rules","rules":[{"target":"a.test","kind":"subdomains","route":"selected_proxy"},{"target":"private","kind":"geoip","route":"block"},{"target":"192.0.2.1","kind":"ip","route":"direct"},{"target":"2001:db8::/32","kind":"cidr","route":"block"}],"total":4}}}"#,
        r#"{"kind":"response","id":28,"outcome":{"status":"ok","response":{"result":"domain_check","decision":{"route":null,"origin":"unknown","matched":null,"overrides":null,"protected":false}}}}"#,
    ] {
        round_trip(wire);
    }
}

/// Collection responses caused the original failure. Check the exact nodes/subscriptions/logs field names
/// that TypeScript clients use.
#[test]
fn collection_responses_use_named_keys() {
    for (wire, key) in [
        (
            r#"{"kind":"response","id":8,"outcome":{"status":"ok","response":{"result":"probes","results":[]}}}"#,
            "results",
        ),
        (
            r#"{"kind":"response","id":7,"outcome":{"status":"ok","response":{"result":"nodes","nodes":[]}}}"#,
            "nodes",
        ),
        (
            r#"{"kind":"response","id":11,"outcome":{"status":"ok","response":{"result":"subscriptions","subscriptions":[]}}}"#,
            "subscriptions",
        ),
        (
            r#"{"kind":"response","id":14,"outcome":{"status":"ok","response":{"result":"logs","logs":[]}}}"#,
            "logs",
        ),
    ] {
        round_trip(wire);
        let frame: Frame = serde_json::from_str(wire).expect("deserializable");
        let value = serde_json::to_value(&frame).expect("serializable");
        assert!(
            value["outcome"]["response"].get(key).is_some(),
            "response is missing named field `{key}`: {value}"
        );
    }
}

#[test]
fn response_shapes() {
    for wire in [
        r#"{"kind":"response","id":1,"outcome":{"status":"error","error":{"code":"core_exited_early","message":"core exited before readiness"}}}"#,
        r#"{"kind":"response","id":2,"outcome":{"status":"ok","response":{"result":"accepted"}}}"#,
        r#"{"kind":"response","id":2,"outcome":{"status":"ok","response":{"result":"probe","sample":{"node_id":"a","at_ms":2,"ttfb_ms":10}}}}"#,
        r#"{"kind":"response","id":3,"outcome":{"status":"ok","response":{"result":"ok"}}}"#,
        r#"{"kind":"response","id":3,"outcome":{"status":"ok","response":{"result":"ok","warning":"Skipped profile 2"}}}"#,
        r#"{"kind":"response","id":11,"outcome":{"status":"ok","response":{"result":"nodes_imported","ids":[]}}}"#,
        r#"{"kind":"response","id":11,"outcome":{"status":"ok","response":{"result":"nodes_imported","ids":["n1","n2"]}}}"#,
        r#"{"kind":"response","id":12,"outcome":{"status":"ok","response":{"result":"subscription_added","id":"sub-2"}}}"#,
        r#"{"kind":"response","id":28,"outcome":{"status":"ok","response":{"result":"subscription_added","id":"sub-3","warning":"Skipped profile 2"}}}"#,
        r#"{"kind":"response","id":28,"outcome":{"status":"ok","response":{"result":"subscription_already_present"}}}"#,
        r#"{"kind":"response","id":4,"outcome":{"status":"ok","response":{"result":"status","stage":"connected","datapath":{}}}}"#,
        r#"{"kind":"response","id":5,"outcome":{"status":"ok","response":{"result":"status","stage":"connecting","phase":"starting_core","datapath":{"pid":4242}}}}"#,
        r#"{"kind":"response","id":6,"outcome":{"status":"ok","response":{"result":"hello","daemon_version":"1.0.0","protocol_version":19,"capabilities":["proxy_mode","stats","remove_local_rules","import_subscription_if_missing","import_legacy_portal","import_link_if_missing"],"pid":1,"started_at_ms":1}}}"#,
        r#"{"kind":"response","id":6,"outcome":{"status":"ok","response":{"result":"hello","daemon_version":"1.0.0","protocol_version":19,"capabilities":["proxy_mode","stats","remove_local_rules","import_subscription_if_missing","import_legacy_portal","import_link_if_missing"],"pid":1,"started_at_ms":1,"diagnostics":{"portal_count":42,"xray_available":true,"helper_available":null}}}}"#,
        r#"{"kind":"response","id":7,"outcome":{"status":"ok","response":{"result":"subscribed","topics":["state"]}}}"#,
        r#"{"kind":"response","id":8,"outcome":{"status":"ok","response":{"result":"settings","socks_listen":"127.0.0.1:1080","log_level":"info"}}}"#,
        r#"{"kind":"response","id":21,"outcome":{"status":"ok","response":{"result":"share_link","link":"https://demo.example/sub"}}}"#,
    ] {
        round_trip(wire);
    }
}

/// I3 requires distinct wire representations for a missing sample and a zero-byte sample.
#[test]
fn unknown_stats_is_not_zero() {
    let unsampled = r#"{"kind":"response","id":1,"outcome":{"status":"ok","response":{"result":"status","stage":"connected","datapath":{}}}}"#;
    let zero = r#"{"kind":"response","id":1,"outcome":{"status":"ok","response":{"result":"status","stage":"connected","datapath":{},"stats":{"uplink_bytes":0,"downlink_bytes":0,"sampled_at_ms":1}}}}"#;
    let a: serde_json::Value =
        serde_json::to_value(serde_json::from_str::<Frame>(unsampled).unwrap()).unwrap();
    let b: serde_json::Value =
        serde_json::to_value(serde_json::from_str::<Frame>(zero).unwrap()).unwrap();
    assert_ne!(
        a, b,
        "the wire format must distinguish unsampled from zero bytes"
    );
    assert!(
        a["outcome"]["response"].get("stats").is_none(),
        "unsampled frames must omit the stats field"
    );
}

#[test]
fn error_codes_are_closed_and_have_no_fallback() {
    // I2 rules out error variants that silently trigger another attempt or path.
    let forbidden = ["retry", "fallback", "degraded", "failover"];
    for code in [
        "invalid_request",
        "not_found",
        "conflict",
        "permission_denied",
        "datapath_unavailable",
        "config_invalid",
        "core_exited_early",
        "helper_unavailable",
        "unsupported",
        "io",
        "internal",
    ] {
        assert!(
            !forbidden.contains(&code),
            "error code `{code}` belongs to a disallowed recovery category"
        );
        let body = tp_contract::error::ErrorBody::new(
            serde_json::from_str(&format!("\"{code}\"")).expect("valid ErrorCode"),
            "x",
        );
        assert_eq!(
            body.code.as_str(),
            code,
            "ErrorCode wire names must be stable"
        );
    }
}

#[test]
fn event_shapes() {
    for wire in [
        r#"{"kind":"event","seq":1,"event":{"event":"state","view":{"stage":"disconnected","datapath":{}}}}"#,
        r#"{"kind":"event","seq":2,"event":{"event":"log","line":{"ts_ms":1,"level":"info","target":"tp-datapath","message":"ready"}}}"#,
        r#"{"kind":"event","seq":3,"event":{"event":"probe","result":{"node_id":"n1","ttfb_ms":42,"at_ms":1}}}"#,
        r#"{"kind":"event","seq":4,"event":{"event":"notice","notice":{"severity":"warning","code":"conflict","message":"the operation is invalid in this state","at_ms":1}}}"#,
    ] {
        round_trip(wire);
    }
}

#[test]
fn serde_rejects_sequence_newtype_under_internal_tag() {
    // Minimal reproduction: the internally tagged newtype containing a sequence compiles but fails to
    // serialize. If serde changes this behavior, reconsider the response shape.
    #[derive(serde::Serialize)]
    #[serde(tag = "result", rename_all = "snake_case")]
    enum BadShape {
        Nodes(Vec<u32>),
    }

    let err = serde_json::to_string(&BadShape::Nodes(vec![1, 2]))
        .expect_err("expected serde to reject this shape; revisit the contract if it now succeeds");
    let message = err.to_string();
    assert!(
        message.contains("sequence"),
        "serde error wording changed to {message}; update the assertion"
    );
}

#[test]
fn omission_is_not_an_explicit_request_to_disable_provider_rules() {
    assert!(serde_json::from_str::<Frame>(
        r#"{"kind":"request","id":23,"request":{"op":"set_routing_source"}}"#
    )
    .is_err());
}

#[test]
fn protocol_version_is_declared() {
    assert_eq!(
        PROTOCOL_VERSION, 19,
        "update this test and the documentation when changing the protocol version"
    );
}

#[test]
fn sample_timestamps_are_positive_even_before_the_epoch() {
    use std::time::{Duration, UNIX_EPOCH};
    use tp_contract::model::timestamp_ms;

    let delta = Duration::from_millis(42);
    assert_eq!(timestamp_ms(UNIX_EPOCH - delta), 1);
    assert_eq!(timestamp_ms(UNIX_EPOCH), 1);
    assert_eq!(timestamp_ms(UNIX_EPOCH + delta), 42);
}
