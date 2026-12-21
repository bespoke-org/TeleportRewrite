//! Remote subscription fetching with `/usr/bin/curl`, local persistence and client-facing views.
//!
//! # Why use system curl?
//!
//! The v0.9.2 repository documented the same choice in `nodes.rs::fetch_subscription`. A user
//! typically updates a subscription a few times a day. Each request needs HTTPS with system
//! certificate trust, gzip and redirects. System curl provides all three on both platforms.
//! Separate invocations cost connection reuse, but avoid the build time and audit burden of the
//! reqwest/rustls dependency tree. Pass arguments directly to the absolute executable path.
//!
//! # Handling subscription URLs and bodies
//!
//! * URLs often include account tokens. Use [`redact_url`] to remove user info, path and query from
//!   logs and errors. For example, `https://user:token@host/x` appears as `https://host/…`.
//!   The interface and the local state file can use the full URL.
//! * Write the state file with mode `0600`. Allow only HTTP and HTTPS.
//! * Limit redirect protocols using `--proto-redir`, so a 302 cannot redirect a fetch to `file://`.
//! * Use `--max-filesize` to reject a declared `Content-Length` over the limit and check the actual
//!   body size before saving. Use `--max-time 20` for slow responses. A chunked response without
//!   a declared size can still be buffered in memory. This implementation assumes user-supplied
//!   subscription URLs and does not implement streaming size enforcement.
//!
//! # Offline testing
//!
//! The integration tests in
//! `tests/e2e_real_xray.rs` exercise fetching, parsing and catalog updates against a local HTTP
//! server, so CI can run them without public internet access.

use tp_contract::error::{bad_request, ErrorBody, ErrorCode};
use tp_contract::model::{SubscriptionId, SubscriptionUsage, SubscriptionView};
use tp_subs::{ParsedNode, MAX_BODY_BYTES};

/// Full on-disk subscription record.
/// The URL may contain tokens. Keep it within the state file, memory and SubscriptionView. Use
/// redact_url for all logs and errors.
#[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SubscriptionRecord {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tcp_routing_enabled: bool,
    pub id: String,
    /// Original user-supplied URL, including any tokens.
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announcement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_web_page_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<SubscriptionUsage>,
    /// Last successful fetch timestamp, or None if a fetch has never succeeded.
    #[serde(default)]
    pub fetched_at_ms: Option<u64>,
    /// Persist fetched nodes so the catalog is available offline after startup.
    #[serde(default)]
    pub nodes: Vec<ParsedNode>,
}

impl SubscriptionRecord {
    pub fn tcp_routing(&self) -> Option<tp_contract::model::TcpRoutingView> {
        use tp_contract::model::{TcpAction, TcpMatch, TcpRoutingView};
        if self.id == "local" {
            return None;
        }
        let mut direct = std::collections::BTreeSet::new();
        let mut portals = 0;
        for node in &self.nodes {
            if node.tcp_rules.is_empty() {
                continue;
            }
            portals += 1;
            for rule in &node.tcp_rules {
                if matches!(rule.action, TcpAction::Direct | TcpAction::DirectIp) {
                    match &rule.matcher {
                        TcpMatch::BitTorrent => {
                            direct.insert("protocol:bittorrent");
                        }
                        TcpMatch::Domains(names) => direct.extend(names.iter().map(String::as_str)),
                    }
                }
            }
        }
        // Never ask users to approve an incomplete list of exceptions.
        if portals == 0 {
            return None;
        }
        Some(TcpRoutingView {
            enabled: self.tcp_routing_enabled,
            portals,
            direct: (direct.iter().map(|name| name.len() + 3).sum::<usize>() <= 16384)
                .then(|| direct.into_iter().map(str::to_owned).collect()),
        })
    }

    pub fn fetched(id: &SubscriptionId, url: &str, parsed: tp_subs::Subscription) -> Self {
        Self {
            tcp_routing_enabled: false,
            id: id.to_string(),
            url: url.to_owned(),
            fetched_at_ms: Some(crate::now_ms()),
            announcement: parsed.announcement,
            profile_title: parsed.profile_title,
            support_url: parsed.support_url,
            profile_web_page_url: parsed.profile_web_page_url,
            usage: parsed.usage,
            nodes: parsed.nodes,
        }
    }
}

/// Use an absolute path because GUI launches can have a different PATH.
const CURL_BIN: &str = "/usr/bin/curl";
/// Maximum time for one curl fetch (--max-time).
const FETCH_TIMEOUT_SECS: u64 = 20;
/// Identify the client to subscription providers.
const USER_AGENT: &str = concat!("Teleport/", env!("CARGO_PKG_VERSION"));

/// Build the UI view and derive the count from the stored nodes.
pub(crate) fn view(record: &SubscriptionRecord, summary: bool) -> SubscriptionView {
    let details = (!summary).then_some(record);
    SubscriptionView {
        tcp_routing: details.and_then(SubscriptionRecord::tcp_routing),
        id: SubscriptionId::new(record.id.clone()),
        url: record.url.clone(),
        announcement: details.and_then(|r| r.announcement.clone()),
        profile_title: record.profile_title.clone(),
        support_url: details.and_then(|r| r.support_url.clone()),
        profile_web_page_url: details.and_then(|r| r.profile_web_page_url.clone()),
        usage: details.and_then(|r| r.usage.clone()),
        node_count: record.nodes.len() as u32,
        fetched_at_ms: record.fetched_at_ms,
    }
}

/// Require an HTTP(S) URL with a hostname.
/// These two checks do not require a URL library.
pub(crate) fn validate_url(raw: &str) -> Result<String, ErrorBody> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(bad_request("Subscription URL is empty"));
    }
    let rest = if let Some(rest) = trimmed.strip_prefix("https://") {
        rest
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        rest
    } else {
        return Err(bad_request(
            "Subscription URL must start with http:// or https://",
        ));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(bad_request("Subscription URL is missing a hostname"));
    }
    if authority.chars().any(char::is_whitespace) {
        return Err(bad_request("Subscription hostname contains whitespace"));
    }
    Ok(trimmed.to_string())
}

/// Reduce the URL to scheme://host/... for logs and errors.
pub(crate) fn redact_url(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            // Strip userinfo up to the @. A valid URL can include a username and token in its
            // authority.
            let host = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            if host.is_empty() {
                format!("{scheme}://…")
            } else {
                format!("{scheme}://{host}/…")
            }
        }
        None => "subscription URL".to_string(),
    }
}

/// Replace the full URL in text such as curl's stderr with its redacted form.
fn redact_text(text: &str, url: &str) -> String {
    if url.is_empty() {
        return text.to_string();
    }
    text.replace(url, &redact_url(url))
}

/// Translate network-related curl exit codes into diagnostic suggestions. For other codes,
/// including --fail's 22 for HTTP errors, return an empty hint.
/// Identify the hint as an inference from curl's exit code and include only the redacted host.
fn network_hint(code: Option<i32>, url: &str) -> String {
    let what = match code {
        Some(6) => "could not resolve the subscription hostname",
        Some(7) => "could not connect to the subscription server",
        Some(28) => "connection to the subscription server timed out",
        Some(35) => "could not establish TLS with the subscription server",
        _ => return String::new(),
    };
    format!(
        " (possible cause: {what}. Check access to other sites and verify the subscription address: {})",
        redact_url(url)
    )
}

/// Fetch and parse a subscription. Redact its URL in every error.
pub(crate) async fn fetch(url: &str) -> Result<tp_subs::Subscription, ErrorBody> {
    // Convert all numeric arguments to strings before building a homogeneous array of string
    // slices.
    let max_time = FETCH_TIMEOUT_SECS.to_string();
    let max_filesize = MAX_BODY_BYTES.to_string();
    let output = tokio::process::Command::new(CURL_BIN)
        .args([
            "--disable",
            "--globoff",
            "--silent",
            // curl 7.84+ extracts headers from the final response after redirects. A header value cannot contain LF.
            "--write-out",
            "\n%header{announce}\n%header{subscription-userinfo}\n%header{profile-title}\
             \n%header{support-url}\n%header{profile-web-page-url}",
            "--show-error",
            // Make curl report HTTP 4xx and 5xx failures directly so an error page cannot
            // masquerade as an invalid subscription.
            "--fail",
            // Follow redirects only to HTTP(S), excluding schemes such as file://.
            "--location",
            "--proto",
            "=https,http",
            "--proto-redir",
            "=https,http",
            // Subscription providers often gzip the body.
            "--compressed",
            "--max-time",
            max_time.as_str(),
            // Let curl reject oversized responses with Content-Length. See the module notes on
            // chunked bodies.
            "--max-filesize",
            max_filesize.as_str(),
            "--user-agent",
            USER_AGENT,
            url,
        ])
        .output()
        .await
        .map_err(|error| {
            ErrorBody::new(ErrorCode::Io, format!("Could not run {CURL_BIN}: {error}"))
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        let reason = if stderr.is_empty() {
            format!("curl exit code {:?}", output.status.code())
        } else {
            stderr.to_string()
        };
        return Err(ErrorBody::new(
            ErrorCode::Io,
            // Keep curl's diagnostic after redaction and append an explicitly qualified network
            // hint when its exit code supports one.
            format!(
                "Could not fetch subscription: {}{}",
                redact_text(&reason, url),
                network_hint(output.status.code(), url)
            ),
        ));
    }
    let mut parts = output.stdout.rsplitn(6, |byte| *byte == b'\n');
    let mut header = || std::str::from_utf8(parts.next()?).ok();
    let account = header();
    let support = header();
    let title = header();
    let userinfo = header();
    let notice = header();
    let body = parts.next().unwrap_or_default();
    if body.len() > MAX_BODY_BYTES {
        return Err(ErrorBody::new(
            ErrorCode::Io,
            format!(
                "Subscription body exceeds {} MiB. Refusing to parse it.",
                MAX_BODY_BYTES / 1024 / 1024
            ),
        ));
    }
    let mut parsed = tp_subs::parse(body)?;
    if let Some(notice) = notice.and_then(tp_subs::parse_announcement) {
        parsed.announcement = Some(notice);
    }
    parsed.usage = userinfo.and_then(tp_subs::parse_userinfo);
    parsed.profile_title = title.and_then(tp_subs::parse_profile_title);
    parsed.support_url = support.and_then(tp_subs::parse_provider_url);
    parsed.profile_web_page_url = account.and_then(tp_subs::parse_provider_url);
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, url: &str) -> SubscriptionRecord {
        SubscriptionRecord {
            id: id.to_string(),
            url: url.to_string(),
            ..Default::default()
        }
    }

    /// Only HTTP(S) URLs with hostnames are valid.
    #[test]
    fn validate_url_accepts_only_http_and_https_with_a_host() {
        assert_eq!(
            validate_url("  https://example.com/api/v1/client/subscribe?token=abc  ")
                .expect("https"),
            "https://example.com/api/v1/client/subscribe?token=abc"
        );
        assert!(validate_url("http://127.0.0.1:8080/sub").is_ok());
        for bad in [
            "",
            "   ",
            "example.com/sub",
            "file:///etc/passwd",
            "https://",
            "https://a b.com/x",
        ] {
            let error = validate_url(bad).expect_err("must reject: {bad}");
            assert_eq!(error.code, ErrorCode::InvalidRequest, "{bad} → {error:?}");
        }
    }

    /// Logs and errors may show the host, but tokens in the path or query must be removed.
    #[test]
    fn redact_url_hides_path_and_query() {
        assert_eq!(
            redact_url("https://example.com/api/v1/client/subscribe?token=SECRET"),
            "https://example.com/…"
        );
        assert_eq!(
            redact_url("http://127.0.0.1:8080/x?t=1"),
            "http://127.0.0.1:8080/…"
        );
        assert_eq!(redact_url("invalid URL"), "subscription URL");
        // Redaction must remove the token.
        assert!(!redact_url("https://a.com/p?token=SECRET").contains("SECRET"));
        assert!(!redact_text(
            "curl: (22) https://a.com/p?token=SECRET returned 403",
            "https://a.com/p?token=SECRET"
        )
        .contains("SECRET"));
    }

    /// Only network errors receive a hint with the redacted host.
    #[test]
    fn network_hint_only_speaks_for_network_exit_codes() {
        let url = "https://user:token@example.com/sub";
        let hint = network_hint(Some(7), url);
        assert!(
            hint.contains("could not connect to the subscription server"),
            "{hint}"
        );
        assert!(hint.contains("https://example.com/…"), "{hint}");
        assert!(
            !hint.contains("token"),
            "hint must not contain the token: {hint}"
        );
        assert!(network_hint(Some(28), url).contains("timed out"));
        assert!(network_hint(Some(6), url).contains("hostname"));
        // HTTP errors (exit 22 from --fail) concern the subscription or address. Do not present
        // them as network failures.
        assert!(network_hint(Some(22), url).is_empty());
        // A missing exit code, for example after a signal, does not justify a hint.
        assert!(network_hint(None, url).is_empty());
    }

    /// Strip userinfo even when validate_url permits credentials in the authority.
    #[test]
    fn redact_url_strips_userinfo_and_never_leaks_a_token() {
        assert_eq!(
            redact_url("https://user:token@example.com/sub"),
            "https://example.com/…"
        );
        assert!(!redact_url("https://user:token@example.com/sub").contains("token"));
        assert!(!redact_text(
            "curl: (22) https://user:token@example.com/sub returned 404",
            "https://user:token@example.com/sub"
        )
        .contains("token"));
        // URLs without userinfo retain the same redacted form.
        assert_eq!(
            redact_url("https://example.com/sub"),
            "https://example.com/…"
        );
    }

    /// validate_url accepts userinfo for users who need it. The full URL belongs only in the state
    /// file and UI.
    #[test]
    fn validate_url_keeps_userinfo_but_redaction_hides_it() {
        let url = validate_url("https://user:token@example.com/sub").expect("userinfo is valid");
        assert!(
            url.contains("token"),
            "stored URL must match the original: {url}"
        );
        assert!(
            !redact_url(&url).contains("token"),
            "logs must not contain userinfo: {}",
            redact_url(&url)
        );
    }

    #[test]
    fn view_reports_the_real_node_count() {
        let mut one = record("sub-1", "https://a.com");
        one.nodes = tp_subs::parse_links("trojan://test@a.example.com:443#n1").unwrap();
        one.announcement = Some("news".into());
        one.support_url = Some("https://example.invalid/support".into());
        one.profile_web_page_url = Some("https://example.invalid/account".into());
        let summary = view(&one, true);
        assert!(summary.support_url.is_none());
        assert!(summary.profile_web_page_url.is_none());
        assert!(summary.announcement.is_none());
        let view = view(&one, false);
        assert_eq!(view.announcement, one.announcement);
        assert_eq!(view.node_count, 1);
        assert_eq!(view.id.as_str(), "sub-1");
    }

    /// Check the on-disk round trip and enforce mode 0600 for token-bearing data.
    #[tokio::test]
    async fn save_and_load_round_trip_with_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("tp-subs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("subscriptions.json");

        let records = vec![record("sub-1", "https://example.com/sub?token=SECRET")];
        // Daemon startup owns directory creation.
        let error = crate::storage::write_json(&path, &records).unwrap_err();
        assert_eq!(error.code, ErrorCode::Io);
        assert!(!dir.exists());
        std::fs::create_dir(&dir).expect("create test state directory");
        let stale = dir.join("subscriptions.teleport-0.tmp");
        std::fs::write(&stale, "old token").unwrap();
        crate::storage::write_json(&path, &records).expect("persist records");
        assert_eq!(std::fs::read_to_string(stale).unwrap(), "old token");

        let mode = std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "subscription state with tokens must have mode 0600"
        );

        let back = crate::storage::read_records::<SubscriptionRecord>(&path)
            .await
            .unwrap();
        assert_eq!(
            back, records,
            "reloaded records must match the saved records"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
