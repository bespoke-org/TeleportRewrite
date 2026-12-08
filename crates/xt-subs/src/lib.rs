//! xt-subs: pure parser for four subscription formats, returning a node list.
//!
//! Owner: backend-2. See docs/architecture/00-CONTRACT-FREEZE.md for the division of responsibilities.
//!
//! Parse a subscription body (&str) into nodes without I/O. The daemon fetches URLs so the parser can be
//! tested independently of the network.
//!
//! Accepted formats:
//!
//! | Format | Contents |
//! |---|---|
//! | [`SubscriptionFormat::UriList`] | One VMess/SS/Trojan/VLESS share link per line |
//! | [`SubscriptionFormat::Base64UriList`] | Base64-encoded share link list |
//! | [`SubscriptionFormat::ClashYaml`] | Clash/Mihomo proxies list |
//! | [`SubscriptionFormat::XrayJson`] | Top-level JSON with outbounds |
//!
//! ## Rejecting malformed entries (I2)
//!
//! The old parser warned and skipped invalid lines, making missing nodes hard to identify. Return
//! InvalidRequest with a line number or entry index and the original fragment. The caller can reject the
//! import or ask the user to fix the subscription.
//!
//! ## Stable NodeId derivation
//!
//! Use unpadded base64url(protocol|host|port|name). A reversible ID such as vless|a.example.com|443|Tokyo
//! 01 lets users identify a node without a lookup. The tuple excludes credentials such as UUIDs and
//! passwords, and remains stable across refreshes when its fields are unchanged.

mod clash;
mod stream;
mod uri;
mod xray_json;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::Serialize;
use xt_contract::error::{bad_request, ErrorBody};
use xt_contract::model::NodeId;

/// Detected source format. Detection selects a parser without changing its output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionFormat {
    UriList,
    Base64UriList,
    ClashYaml,
    XrayJson,
}

/// Parsed subscription node.
///
/// id uses the stable derivation above; protocol names the upstream
/// VMess/VLESS/Trojan/Shadowsocks/SOCKS/HTTP protocol. endpoint is a host:port pair with brackets around
/// IPv6. outbound contains Xray protocol, settings and streamSettings; xt-xrayconf alone assigns its
/// `node-<id>` tag.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ParsedNode {
    pub id: NodeId,
    pub name: String,
    pub protocol: String,
    pub endpoint: String,
    pub outbound: serde_json::Value,
}

/// Parse result with the format actually used.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Subscription {
    pub format: SubscriptionFormat,
    pub nodes: Vec<ParsedNode>,
}

/// Detect the format and parse the subscription body.
pub fn parse(body: &str) -> Result<Subscription, ErrorBody> {
    let trimmed = body.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err(bad_request("Subscription body is empty; there are no nodes to parse"));
    }

    match detect(trimmed)? {
        SubscriptionFormat::UriList => Ok(Subscription {
            format: SubscriptionFormat::UriList,
            nodes: parse_links(trimmed)?,
        }),
        SubscriptionFormat::Base64UriList => {
            let decoded = uri::decode_base64(trimmed).map_err(|reason| {
                bad_request("Subscription is not valid base64")
                    .with_detail(serde_json::json!({ "reason": reason }))
            })?;
            let text = String::from_utf8(decoded).map_err(|err| {
                bad_request("Decoded base64 subscription is not UTF-8")
                    .with_detail(serde_json::json!({ "reason": err.to_string() }))
            })?;
            Ok(Subscription {
                format: SubscriptionFormat::Base64UriList,
                nodes: parse_links(&text)?,
            })
        }
        SubscriptionFormat::ClashYaml => Ok(Subscription {
            format: SubscriptionFormat::ClashYaml,
            nodes: clash::parse(trimmed)?,
        }),
        SubscriptionFormat::XrayJson => Ok(Subscription {
            format: SubscriptionFormat::XrayJson,
            nodes: xray_json::parse(trimmed)?,
        }),
    }
}

/// Parse a list containing VMess, SS, Trojan or VLESS share links.
///
/// Manual imports, single test nodes and decoded base64 subscriptions can call this directly without format
/// detection.
pub fn parse_links(text: &str) -> Result<Vec<ParsedNode>, ErrorBody> {
    let mut nodes = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        // Blank lines contain no node entries and can be skipped safely.
        if line.is_empty() {
            continue;
        }
        nodes.push(uri::parse_share_link(line, idx + 1)?);
    }
    if nodes.is_empty() {
        return Err(bad_request("Subscription contains no nodes (no vmess/ss/trojan/vless links)"));
    }
    Ok(nodes)
}

/// Detect a format or return a readable error. Do not try another parser after a failure.
fn detect(body: &str) -> Result<SubscriptionFormat, ErrorBody> {
    if body.starts_with('{') {
        // Input identified as JSON must parse as JSON. A shape error does not turn it into base64.
        return Ok(SubscriptionFormat::XrayJson);
    }
    if body.contains("proxies:") || body.contains("proxy-groups:") {
        return Ok(SubscriptionFormat::ClashYaml);
    }
    if uri::looks_like_link_list(body) {
        return Ok(SubscriptionFormat::UriList);
    }
    if let Ok(decoded) = uri::decode_base64(body) {
        if let Ok(text) = String::from_utf8(decoded) {
            let text_trimmed = text.trim();
            if uri::looks_like_link_list(text_trimmed) || text_trimmed.starts_with('{') {
                return Ok(SubscriptionFormat::Base64UriList);
            }
        }
    }
    Err(bad_request(
        "Unrecognized subscription format: expected share links, base64 subscription, Clash YAML or Xray JSON",
    )
    .with_detail(serde_json::json!({ "head": snippet(body, 120) })))
}

/// All parsers derive NodeId here so importing the same server in a different format preserves selection.
pub(crate) fn node_id(protocol: &str, host: &str, port: u16, name: &str) -> NodeId {
    // Lowercase DNS names so case alone cannot produce a second ID for one server.
    let canonical = format!("{protocol}|{}|{port}|{name}", host.to_ascii_lowercase());
    NodeId::new(URL_SAFE_NO_PAD.encode(canonical))
}

/// Assemble id, endpoint and outbound consistently across parsers.
pub(crate) fn assemble(
    protocol: &str,
    host: &str,
    port: u16,
    name: String,
    settings: serde_json::Value,
    stream: serde_json::Value,
) -> ParsedNode {
    let name = if name.trim().is_empty() { format!("{host}:{port}") } else { name };
    ParsedNode {
        id: node_id(protocol, host, port, &name),
        name,
        protocol: protocol.to_string(),
        endpoint: endpoint_of(host, port),
        outbound: serde_json::json!({
            "protocol": protocol,
            "settings": settings,
            "streamSettings": stream,
        }),
    }
}

/// Format host:port, enclosing IPv6 in brackets as in [::1]:443 and SocketAddr.
pub(crate) fn endpoint_of(host: &str, port: u16) -> String {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Standard entry error with the original line number or index and raw text.
pub(crate) fn entry_error(where_: Where, reason: impl Into<String>) -> ErrorBody {
    let reason = reason.into();
    match where_ {
        Where::LineRaw(line, raw) => bad_request(format!("Failed to parse line {line}: {reason}")).with_detail(
            serde_json::json!({ "line": line, "raw": raw, "reason": reason }),
        ),
        Where::Index(index, raw) => bad_request(format!("Failed to parse entry {index}: {reason}")).with_detail(
            serde_json::json!({ "index": index, "raw": raw, "reason": reason }),
        ),
    }
}

/// Locate the invalid entry by line or index and retain its original text.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Where<'a> {
    LineRaw(usize, &'a str),
    Index(usize, &'a str),
}

/// Truncate to max characters and append an ellipsis. Slicing UTF-8 at an arbitrary byte would panic for
/// multibyte node names.
pub(crate) fn snippet(text: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, ch) in text.chars().enumerate() {
        if i >= max {
            out.push('…');
            return out;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_id_is_stable_readable_and_credential_free() {
        let a = node_id("vless", "A.Example.com", 443, "Tokyo – 01");
        let b = node_id("vless", "a.example.com", 443, "Tokyo – 01");
        assert_eq!(a, b, "host case must not change the ID");

        let decoded = URL_SAFE_NO_PAD.decode(a.as_str()).expect("ID must decode");
        assert_eq!(String::from_utf8(decoded).expect("utf8"), "vless|a.example.com|443|Tokyo – 01");

        let other = node_id("vless", "a.example.com", 8443, "Tokyo – 01");
        assert_ne!(a, other, "a different port must produce a different ID");

        // Credentials are excluded: the same tuple always yields the same ID.
        let with_secret = node_id("vless", "a.example.com", 443, "Tokyo – 01");
        assert_eq!(a, with_secret);
    }

    #[test]
    fn base64_subscription_of_vless_links_parses() {
        let links = "vless://11111111-1111-1111-1111-111111111111@a.example.com:443?encryption=none&security=tls&sni=a.example.com#A\n\
                     vless://22222222-2222-2222-2222-222222222222@b.example.com:8443?encryption=none&security=reality&pbk=PUB&sid=ab&sni=www.apple.com#B";
        let packed = base64::engine::general_purpose::STANDARD.encode(links);
        let sub = parse(&packed).expect("base64 subscription should parse");
        assert_eq!(sub.format, SubscriptionFormat::Base64UriList);
        assert_eq!(sub.nodes.len(), 2);
        assert_eq!(sub.nodes[0].name, "A");
        assert_eq!(sub.nodes[1].endpoint, "b.example.com:8443");
        assert_eq!(sub.nodes[1].protocol, "vless");
    }

    #[test]
    fn empty_subscription_is_an_error_not_an_empty_list() {
        let err = parse("   \n").expect_err("empty subscription must fail");
        assert!(err.message.contains("empty"), "{err:?}");
    }

    #[test]
    fn unrecognizable_body_is_an_error_with_head() {
        let err = parse("hello, this is not a subscription").expect_err("expected an error");
        let detail = err.detail.expect("includes original fragment");
        assert!(detail["head"].as_str().is_some_and(|h| h.contains("hello")));
    }
}
