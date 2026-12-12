//! Render transport and TLS fields as Xray streamSettings JSON.
//!
//! Share links, Clash YAML and Xray JSON describe the same transport fields. Keep the Xray field names in
//! one renderer to prevent misspellings that only surface during configuration or connection.
//!
//! Accept the eight listed network types and three security modes. Reject unknown values instead of
//! interpreting them as TCP.

use serde_json::{json, Map, Value};
use tp_contract::error::{bad_request, ErrorBody};

use crate::snippet;

#[derive(Clone, Debug, Default)]
pub(crate) struct Stream {
    /// Xray streamSettings.network: tcp/ws/grpc/http/httpupgrade/xhttp/kcp/quic.
    pub network: String,
    pub host: String,
    pub path: String,
    pub service_name: String,
    pub mode: String,
    pub header_type: String,
    pub quic_key: String,
    pub quic_security: String,
    /// `none` / `tls` / `reality`.
    pub security: String,
    pub sni: String,
    pub alpn: Vec<String>,
    pub fingerprint: String,
    pub allow_insecure: bool,
    pub public_key: String,
    pub short_id: String,
    pub spider_x: String,
}

impl Stream {
    pub(crate) fn with_network(network: &str) -> Self {
        Self {
            network: normalize_network(network),
            path: "/".into(),
            security: "none".into(),
            spider_x: "/".into(),
            ..Default::default()
        }
    }
}

/// Normalize parser output to Xray network names. Share links commonly use h2 for http.
fn normalize_network(network: &str) -> String {
    match network.to_ascii_lowercase().as_str() {
        "h2" => "http".into(),
        other => other.into(),
    }
}

/// Build streamSettings. The raw fragment identifies the entry in error messages.
pub(crate) fn render(stream: &Stream, raw: &str) -> Result<Value, ErrorBody> {
    let network = normalize_network(&stream.network);
    let security = match stream.security.to_ascii_lowercase().as_str() {
        "" => "none".into(),
        "xtls" => "tls".into(),
        other => other.to_string(),
    };

    let mut out = Map::new();
    out.insert("network".into(), Value::String(network.clone()));
    out.insert("security".into(), Value::String(security.clone()));

    match security.as_str() {
        "none" => {}
        "tls" => {
            let mut tls = Map::new();
            tls.insert("serverName".into(), Value::String(server_name(stream)));
            tls.insert("allowInsecure".into(), Value::Bool(stream.allow_insecure));
            if !stream.alpn.is_empty() {
                tls.insert("alpn".into(), json!(stream.alpn));
            }
            if !stream.fingerprint.is_empty() {
                // Preserve a supplied uTLS fingerprint because it affects active-probing resistance.
                tls.insert(
                    "fingerprint".into(),
                    Value::String(stream.fingerprint.clone()),
                );
            }
            out.insert("tlsSettings".into(), Value::Object(tls));
        }
        "reality" => {
            if stream.public_key.is_empty() {
                return Err(bad_request(format!(
                    "REALITY is missing its public key (pbk / public-key): {}",
                    snippet(raw, 120)
                )));
            }
            out.insert(
                "realitySettings".into(),
                json!({
                    "serverName": server_name(stream),
                    "fingerprint": if stream.fingerprint.is_empty() { "chrome".to_string() } else { stream.fingerprint.clone() },
                    "publicKey": stream.public_key,
                    "shortId": stream.short_id,
                    "spiderX": if stream.spider_x.is_empty() { "/".to_string() } else { stream.spider_x.clone() },
                    "show": false
                }),
            );
        }
        other => {
            return Err(bad_request(format!(
                "Unsupported security mode {other} (expected none/tls/reality): {}",
                snippet(raw, 120)
            )))
        }
    }

    match network.as_str() {
        "tcp" => {}
        "ws" => {
            let mut ws = Map::new();
            ws.insert("path".into(), Value::String(if stream.path.is_empty() { "/".into() } else { stream.path.clone() }));
            if !stream.host.is_empty() {
                // Omit an empty Host header so Xray can use SNI.
                ws.insert("headers".into(), json!({ "Host": stream.host }));
            }
            out.insert("wsSettings".into(), Value::Object(ws));
        }
        "grpc" => {
            out.insert("grpcSettings".into(), json!({ "serviceName": stream.service_name }));
        }
        "httpupgrade" => {
            out.insert("httpupgradeSettings".into(), json!({ "path": stream.path, "host": stream.host }));
        }
        "xhttp" => {
            out.insert(
                "xhttpSettings".into(),
                json!({ "path": stream.path, "host": stream.host, "mode": if stream.mode.is_empty() { "auto" } else { &stream.mode } }),
            );
        }
        "quic" => {
            out.insert("quicSettings".into(), json!({ "key": stream.quic_key, "security": stream.quic_security }));
        }
        "kcp" => {
            out.insert(
                "kcpSettings".into(),
                json!({ "header": { "type": if stream.header_type.is_empty() { "none" } else { &stream.header_type } } }),
            );
        }
        "http" => {
            let hosts = if stream.host.is_empty() { Vec::new() } else { vec![stream.host.clone()] };
            out.insert("httpSettings".into(), json!({ "host": hosts, "path": stream.path }));
        }
        other => {
            return Err(bad_request(format!(
                "Unsupported transport network {other} (expected tcp/ws/grpc/http/httpupgrade/xhttp/kcp/quic): {}",
                snippet(raw, 120)
            )))
        }
    }

    Ok(Value::Object(out))
}

/// Default SNI to the hostname used by most servers, otherwise the core would send an empty SNI.
fn server_name(stream: &Stream) -> String {
    if stream.sni.is_empty() {
        stream.host.clone()
    } else {
        stream.sni.clone()
    }
}
