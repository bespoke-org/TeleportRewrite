//! tp-subs: pure parser for four subscription formats, returning a node list.
//!
//! Parse a subscription body into nodes without I/O. The daemon fetches URLs so the parser can be
//! tested independently of the network.
//!
//! Accepted formats:
//!
//! | Format | Contents |
//! |---|---|
//! | [`SubscriptionFormat::UriList`] | One VMess/SS/Trojan/VLESS/Hysteria 2 share link per line |
//! | [`SubscriptionFormat::Base64UriList`] | Base64-encoded share link list |
//! | [`SubscriptionFormat::ClashYaml`] | Clash/Mihomo proxies list |
//! | [`SubscriptionFormat::XrayJson`] | Xray object or array of profiles |
//!
//! ## Rejecting malformed entries (I2)
//!
//! Xray arrays contain independent profiles. Report skipped positions without including provider
//! data. Other formats remain strict and fail on the first invalid entry.
//!
//! ## Stable NodeId derivation
//!
//! Use unpadded base64url(protocol|host|port|name). A reversible ID such as vless|a.example.com|443|Tokyo
//! 01 lets users identify a node without a lookup. The tuple excludes credentials such as UUIDs and
//! passwords, and remains stable across refreshes when its fields are unchanged.

mod clash;
mod dns;
mod hysteria;
mod migration;
mod routing;
mod stream;
mod uri;
mod vless;
mod xray_json;

pub use dns::DnsPolicy;
pub use migration::require_explicit_security;
pub use routing::{parse_ip_target, valid_geoip, valid_geosite};
pub use xray_json::{member_host, tunnel_endpoints, tunnel_hosts};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use tp_contract::error::{bad_request, ErrorBody};
use tp_contract::model::{NodeId, SubscriptionUsage};

/// Size budget for a subscription download and for resolver URLs copied across its nodes.
pub const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;

/// Detected source format. Detection selects a parser without changing its output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionFormat {
    UriList,
    Base64UriList,
    ClashYaml,
    XrayJson,
}

/// Parsed node and private on-disk record. The outbound and original link can contain credentials.
///
/// The ID uses the stable derivation above. The endpoint brackets IPv6 hosts. The outbound
/// holds a single proxy or a self-contained Xray balancer profile with tagged members.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParsedNode {
    pub id: NodeId,
    pub name: String,
    pub protocol: String,
    pub endpoint: String,
    pub outbound: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sniffing: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tcp_rules: Vec<tp_contract::model::TcpRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dns: Option<DnsPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_link: Option<String>,
}

/// Parse result with the format actually used.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Subscription {
    pub format: SubscriptionFormat,
    pub nodes: Vec<ParsedNode>,
    pub warning: Option<String>,
    pub announcement: Option<String>,
    pub profile_title: Option<String>,
    pub support_url: Option<String>,
    pub profile_web_page_url: Option<String>,
    pub usage: Option<SubscriptionUsage>,
}

/// Detect the format and parse the subscription body.
pub fn parse(body: impl AsRef<[u8]>) -> Result<Subscription, ErrorBody> {
    let body = trim_body(body.as_ref());
    if body.is_empty() {
        return Err(bad_request(
            "Subscription body is empty; there are no nodes to parse",
        ));
    }

    // Inspect valid lines for format detection. Each parser validates all non-notice bytes.
    let mut lines = feed_lines(body).filter_map(|line| std::str::from_utf8(line).ok());
    let mut announcement = None;
    let mut warning = None;
    let (format, nodes) = if body.starts_with(b"[") || body.starts_with(b"{") {
        let (nodes, notice) = xray_json::parse(utf8(body)?)?;
        warning = notice;
        (SubscriptionFormat::XrayJson, nodes)
    } else if lines.clone().any(|line| {
        !line.trim_start().starts_with('#')
            && uri::scheme(line).is_none()
            && (line.contains("proxies:") || line.contains("proxy-groups:"))
    }) {
        let yaml = yaml_after_comments(body, &mut announcement)?;
        (SubscriptionFormat::ClashYaml, clash::parse(yaml)?)
    } else if lines.any(|line| uri::scheme(line).is_some()) {
        (
            SubscriptionFormat::UriList,
            parse_link_list(body, &mut announcement)?,
        )
    } else {
        let text = utf8(body)?;
        let decoded = uri::decode_base64(text).map_err(|_| {
            bad_request(
                "Unrecognized subscription format: expected share links, base64 subscription, Clash YAML or Xray JSON",
            )
            .with_detail(serde_json::json!({ "head": snippet(text, 120) }))
        })?;
        (
            SubscriptionFormat::Base64UriList,
            parse_link_list(trim_body(&decoded), &mut announcement)?,
        )
    };

    Ok(Subscription {
        format,
        nodes,
        warning,
        announcement,
        profile_title: None,
        support_url: None,
        profile_web_page_url: None,
        usage: None,
    })
}

// Match YAML's line breaks so a notice cannot absorb the next field. Keep the terminator
// for slicing off leading comments, counting CRLF as a single break.
fn feed_lines(mut body: &[u8]) -> impl Iterator<Item = &[u8]> + Clone {
    std::iter::from_fn(move || {
        if body.is_empty() {
            return None;
        }
        let end = (0..body.len())
            .find_map(|i| match &body[i..] {
                [b'\r', b'\n', ..] | [0xc2, 0x85, ..] => Some(i + 2),
                [b'\r' | b'\n', ..] => Some(i + 1),
                [0xe2, 0x80, 0xa8 | 0xa9, ..] => Some(i + 3),
                _ => None,
            })
            .unwrap_or(body.len());
        let (line, rest) = body.split_at(end);
        body = rest;
        Some(line)
    })
}

fn trim_body(body: &[u8]) -> &[u8] {
    body.strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(body)
        .trim_ascii()
}

fn utf8(bytes: &[u8]) -> Result<&str, ErrorBody> {
    std::str::from_utf8(bytes).map_err(|_| bad_request("Subscription body is not valid UTF-8"))
}

// A later indented line can be part of a multiline password.
fn yaml_after_comments<'a>(
    mut body: &'a [u8],
    announcement: &mut Option<String>,
) -> Result<&'a str, ErrorBody> {
    for line in feed_lines(body) {
        let trimmed = line.trim_ascii_start();
        if !trimmed.starts_with(b"#") && !utf8(trimmed)?.trim().is_empty() {
            break;
        }
        if !take_announcement(line, announcement) {
            utf8(line)?;
        }
        body = &body[line.len()..];
    }
    utf8(body)
}

/// Parse the final response's subscription-userinfo header independently of its portals.
pub fn parse_userinfo(header: &str) -> Option<SubscriptionUsage> {
    let field = |key: &str| {
        let mut values = header.split(';').filter_map(|part| {
            let (name, value) = part.split_once('=')?;
            name.trim().eq_ignore_ascii_case(key).then(|| value.trim())
        });
        let value = values.next()?;
        if values.next().is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        value.parse::<i64>().ok()
    };
    // Foundation's byte count formatter requires a signed 64-bit count.
    let used_bytes = field("upload")
        .zip(field("download"))
        .and_then(|(up, down)| up.checked_add(down));
    let total_bytes = field("total");
    // Unix seconds through the end of year 9999. Reject milliseconds and zero.
    let expires_at_ms = field("expire")
        .filter(|s| (1..=253_402_300_799).contains(s))
        .map(|s| s as u64 * 1000);
    if used_bytes.is_none() && total_bytes.is_none() && expires_at_ms.is_none() {
        return None;
    }
    Some(SubscriptionUsage {
        used_bytes,
        total_bytes,
        expires_at_ms,
    })
}

// Recognize the key before validating the value so malformed notice bytes cannot reject portals.
fn take_announcement(line: &[u8], announcement: &mut Option<String>) -> bool {
    let Some(field) = line.trim_ascii_start().strip_prefix(b"#") else {
        return false;
    };
    let mut parts = field.splitn(2, |&b| b == b':');
    let key = parts.next().unwrap_or_default().trim_ascii();
    if !key.eq_ignore_ascii_case(b"announce") {
        return false;
    }
    if announcement.is_none() {
        *announcement = parts
            .next()
            .and_then(|v| std::str::from_utf8(v).ok())
            .and_then(parse_announcement);
    }
    true
}

/// Reject credentials and malformed links that a browser would silently repair.
pub fn parse_provider_url(value: &str) -> Option<String> {
    const MAX_URL_BYTES: usize = 4096;
    if value.len() > MAX_URL_BYTES {
        return None;
    }
    let invalid = std::cell::Cell::new(false);
    let url = url::Url::options()
        .syntax_violation_callback(Some(&|_| invalid.set(true)))
        .parse(value)
        .ok()?;
    (!invalid.get()
        && matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.as_str().len() <= MAX_URL_BYTES)
        .then(|| url.into())
}

/// Titles share the notice encoding but must fit on one line in the picker.
pub fn parse_profile_title(value: &str) -> Option<String> {
    parse_announcement(value).filter(|title| {
        title.len() <= 512 && !title.contains(['\n', '\r', '\t', '\u{2028}', '\u{2029}'])
    })
}

/// Provider notices are optional plain text, even when received as Base64.
pub fn parse_announcement(value: &str) -> Option<String> {
    const MAX_NOTICE_BYTES: usize = 4096;
    let value = value.trim();
    if value.len() > 2 * MAX_NOTICE_BYTES {
        return None;
    }
    let decoded;
    let text = if let Some((_, encoded)) = value
        .split_once(':')
        .filter(|(prefix, _)| prefix.eq_ignore_ascii_case("base64"))
    {
        decoded = String::from_utf8(uri::decode_base64(encoded).ok()?).ok()?;
        decoded.trim()
    } else {
        value
    };
    if text.is_empty()
        || text.len() > MAX_NOTICE_BYTES
        || text.chars().any(|c| {
            (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
    {
        return None;
    }
    Some(text.to_owned())
}

/// Parse a list containing VMess, SS, Trojan, Hysteria 2 or VLESS share links.
///
/// Manual imports, single test nodes and decoded base64 subscriptions can call this directly without format
/// detection.
pub fn parse_links(text: &str) -> Result<Vec<ParsedNode>, ErrorBody> {
    parse_link_list(text.as_bytes(), &mut None)
}

fn parse_link_list(
    body: &[u8],
    announcement: &mut Option<String>,
) -> Result<Vec<ParsedNode>, ErrorBody> {
    let mut nodes = Vec::new();
    for (idx, raw) in feed_lines(body).enumerate() {
        if take_announcement(raw, announcement) {
            continue;
        }
        let line = utf8(raw)?.trim();
        if line.is_empty() {
            continue;
        }
        let mut node = uri::parse_share_link(line, idx + 1)?;
        node.original_link = Some(line.to_owned());
        nodes.push(node);
    }
    if nodes.is_empty() {
        return Err(bad_request("Subscription contains no nodes"));
    }
    Ok(nodes)
}

fn validate_pins(pins: &str) -> Result<(), &'static str> {
    for hash in pins.split(',') {
        let hash = hash.trim().replace(':', "");
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid SHA-256 certificate pin");
        }
    }
    Ok(())
}

/// All parsers derive NodeId here so importing the same server in a different format preserves selection.
pub(crate) fn node_id(protocol: &str, host: &str, port: u16, name: &str) -> NodeId {
    // Lowercase DNS names so case alone cannot produce a second ID for one server.
    let canonical = format!("{protocol}|{}|{port}|{name}", host.to_ascii_lowercase());
    NodeId::new(URL_SAFE_NO_PAD.encode(canonical))
}

fn vnext(address: &str, port: u16, account: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "vnext": [{ "address": address, "port": port, "users": [account] }] })
}

fn vmess_settings(
    address: &str,
    port: u16,
    id: &str,
    alter_id: u32,
    cipher: Option<&str>,
) -> serde_json::Value {
    let cipher = cipher.unwrap_or_default().to_ascii_lowercase();
    let security = match cipher.as_str() {
        "none" | "zero" | "aes-128-gcm" | "chacha20-poly1305" => cipher.as_str(),
        _ => "auto",
    };
    let account = serde_json::json!({
        "id": id, "alterId": alter_id, "security": security, "level": 0
    });
    vnext(address, port, account)
}

fn vless_settings(
    address: &str,
    port: u16,
    id: &str,
    encryption: Option<&str>,
    flow: Option<&str>,
) -> serde_json::Value {
    // Providers can require an encryption method other than none.
    let mut account =
        serde_json::json!({ "id": id, "encryption": encryption.unwrap_or("none"), "level": 0 });
    if let Some(flow) = flow.filter(|s| !s.is_empty()) {
        account["flow"] = flow.into();
    }
    vnext(address, port, account)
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
    let name = if name.trim().is_empty() {
        format!("{host}:{port}")
    } else {
        name
    };
    ParsedNode {
        id: node_id(protocol, host, port, &name),
        name,
        protocol: protocol.to_string(),
        endpoint: endpoint_of(host, port),
        sniffing: None,
        tcp_rules: Vec::new(),
        dns: None,
        original_link: None,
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
        Where::LineRaw(line, raw) => bad_request(format!("Failed to parse line {line}: {reason}"))
            .with_detail(serde_json::json!({ "line": line, "raw": raw, "reason": reason })),
        Where::Index(index, raw) => bad_request(format!("Failed to parse entry {index}: {reason}"))
            .with_detail(serde_json::json!({ "index": index, "raw": raw, "reason": reason })),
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
    fn userinfo_distinguishes_unlimited_missing_and_malformed_fields() {
        let unlimited =
            parse_userinfo("TOTAL = 0; upload=0; download=0; expire=0; other=1").unwrap();
        assert_eq!(unlimited.used_bytes, Some(0));
        assert_eq!(unlimited.total_bytes, Some(0));
        assert_eq!(unlimited.expires_at_ms, None);
        let partial = parse_userinfo("download=12; expire=1800000000").unwrap();
        assert_eq!(partial.used_bytes, None);
        assert_eq!(partial.total_bytes, None);
        assert_eq!(partial.expires_at_ms, Some(1_800_000_000_000));
        let malformed = parse_userinfo("upload=4; download=7; total=oops; expire=-1").unwrap();
        assert_eq!(malformed.used_bytes, Some(11));
        assert_eq!(malformed.total_bytes, None);
        assert_eq!(malformed.expires_at_ms, None);
        for header in [
            "",
            "upload=1; download=bad; total=-1; expire=never",
            "upload=3; upload=1; download=2; total=0; total=4; expire=1800000000000",
            "upload=9223372036854775807; download=1; total=18446744073709551615",
        ] {
            assert_eq!(parse_userinfo(header), None);
        }
    }

    #[test]
    fn notices_are_metadata_in_plain_and_encoded_lists() {
        let link = "trojan://fake@node.example:443#Portal";
        let list = format!("#Announce: base64:SGVsbG8K8J+MjQ==\r\n{link}");
        for feed in [list.clone(), URL_SAFE_NO_PAD.encode(&list)] {
            let parsed = parse(&feed).unwrap();
            assert_eq!(parsed.announcement.as_deref(), Some("Hello\n🌍"));
            assert_eq!(parsed.nodes, parse_links(link).unwrap());
        }
        let feed = format!("{link}\n#announce: proxies: maintenance");
        assert_eq!(
            parse(&feed).unwrap().announcement.as_deref(),
            Some("proxies: maintenance")
        );
        assert!(parse(format!("#announce: Test\n{link}\ninvalid")).is_err());
    }

    #[test]
    fn mixed_line_endings_keep_portals_out_of_notices() {
        let list = "#announce: Hello\rtrojan://fake@node.example:443#First\r\ntrojan://fake@node.example:444#Second";
        let parsed = parse(list).unwrap();
        assert_eq!(parsed.announcement.as_deref(), Some("Hello"));
        assert_eq!(parsed.nodes.len(), 2);
        let err = parse(format!("{list}\ninvalid")).unwrap_err();
        assert_eq!(err.detail.unwrap()["line"], 4);
    }

    #[test]
    fn encoded_lists_accept_a_bom_before_the_notice() {
        let list = "\u{feff}#announce: Hello\ntrojan://fake@node.example:443#Portal";
        let parsed = parse(URL_SAFE_NO_PAD.encode(list)).unwrap();
        assert_eq!(parsed.announcement.as_deref(), Some("Hello"));
        assert_eq!(parsed.nodes.len(), 1);
    }

    #[test]
    fn provider_links_require_absolute_web_urls() {
        for valid in [
            "https://example.invalid/account?token=a%2Fb#usage",
            "http://[::1]:8080/help",
        ] {
            assert_eq!(parse_provider_url(valid).as_deref(), Some(valid));
        }
        for invalid in [
            "",
            "/help",
            "//example.invalid",
            "file:///tmp/a",
            "javascript:alert(1)",
            "https:example.invalid",
            "https:///help",
            "https://",
            "https://host:99999",
            "https://name:pass@example.invalid",
            "https://example.invalid/a b",
            "https://example.invalid/%zz",
            "https://example.invalid/\nhelp",
            &format!("https://example.invalid/{}", "a".repeat(4096)),
        ] {
            assert_eq!(parse_provider_url(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn profile_titles_are_single_line_text() {
        assert_eq!(parse_profile_title(" North ").as_deref(), Some("North"));
        assert_eq!(
            parse_profile_title("BASE64:8J+MjQ==").as_deref(),
            Some("🌍")
        );
        for title in [
            " ",
            "base64:!!!",
            "base64:/w==",
            "base64:QQpC",
            "a\tb",
            "a\u{2028}b",
            "\u{202e}abc",
            &"x".repeat(513),
        ] {
            assert_eq!(parse_profile_title(title), None);
        }
    }

    #[test]
    fn announcement_encoding_is_case_insensitive() {
        assert_eq!(
            parse_announcement("Base64:SGVsbG8=").as_deref(),
            Some("Hello")
        );
        assert_eq!(parse_announcement("BASE64:!!!"), None);
    }

    #[test]
    fn invalid_utf8_is_ignored_only_in_notices() {
        let list = b"#announce: hi\xff\ntrojan://fake@node.example:443#Portal";
        for parsed in [parse(list), parse(URL_SAFE_NO_PAD.encode(list))] {
            let parsed = parsed.unwrap();
            assert_eq!(parsed.announcement, None);
            assert_eq!(parsed.nodes.len(), 1);
        }
        let invalid = b"#announce: Hello\ntrojan://fake@node.example:443#Portal\xff";
        assert!(parse(invalid).is_err());
        assert!(parse(URL_SAFE_NO_PAD.encode(invalid)).is_err());
    }

    #[test]
    fn only_leading_yaml_comments_can_announce() {
        let yaml = "proxies:
  - name: Test
    type: ss
    server: node.example
    port: 443
    cipher: chacha20-ietf-poly1305
    password: |-
      #announce: private";
        assert_eq!(parse(yaml).unwrap().announcement, None);
        let malformed = format!("#announce: a\x01b\n{yaml}");
        assert_eq!(parse(&malformed).unwrap(), parse(yaml).unwrap());
        for separator in ["\n", "\r", "\r\n", "\u{85}", "\u{2028}", "\u{2029}"] {
            let feed = format!("#announce: Public{separator}secret: private\n{yaml}");
            assert_eq!(parse(feed).unwrap().announcement.as_deref(), Some("Public"));
        }
    }

    #[test]
    fn malformed_notices_do_not_reject_valid_portals() {
        for value in [
            " ",
            "base64:???",
            "base64:/w==",
            "a\0b",
            "a\u{202e}b",
            &"x".repeat(4097),
        ] {
            let feed = format!("#announce: {value}\ntrojan://fake@node.example:443#Portal");
            let parsed = parse(&feed).unwrap();
            assert_eq!(parsed.announcement, None);
            assert_eq!(parsed.nodes.len(), 1);
        }
    }

    #[test]
    fn node_id_is_stable_readable_and_credential_free() {
        let a = node_id("vless", "A.Example.com", 443, "Tokyo – 01");
        let b = node_id("vless", "a.example.com", 443, "Tokyo – 01");
        assert_eq!(a, b, "host case must not change the ID");

        let decoded = URL_SAFE_NO_PAD.decode(a.as_str()).expect("ID must decode");
        assert_eq!(
            String::from_utf8(decoded).expect("utf8"),
            "vless|a.example.com|443|Tokyo – 01"
        );

        let other = node_id("vless", "a.example.com", 8443, "Tokyo – 01");
        assert_ne!(a, other, "a different port must produce a different ID");

        // Credentials are excluded: the same tuple always yields the same ID.
        let with_secret = node_id("vless", "a.example.com", 443, "Tokyo – 01");
        assert_eq!(a, with_secret);
    }

    #[test]
    fn plain_and_base64_lists_retain_each_original_link() {
        let first = "trojan://fake@a.example:443?extra=%2B#One";
        let second = "trojan://other@b.example:443#Two";
        let body = format!("#announce: Test\n {first} \r\n{second}\n");
        let encoded = base64::engine::general_purpose::STANDARD.encode(&body);
        for payload in [body, encoded] {
            let imported = parse(payload).unwrap();
            assert_eq!(imported.nodes[0].original_link.as_deref(), Some(first));
            assert_eq!(imported.nodes[1].original_link.as_deref(), Some(second));
        }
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
