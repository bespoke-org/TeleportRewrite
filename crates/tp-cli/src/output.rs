use std::fmt::Write;
use std::io::IsTerminal;

use tp_contract::model::{
    ConnectPhase, ConnectionView, NodeId, NodeView, ProbeResult, RunMode, Stage, SubscriptionView,
};
use unicode_width::UnicodeWidthStr;
use url::Url;

pub(super) fn warn(message: Option<&str>) {
    if let Some(message) = message {
        eprintln!("Warning: {}", clean(message));
    }
}

// Provider-supplied names must not create extra rows or terminal escape sequences.
pub(super) fn clean(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                '�'
            } else {
                c
            }
        })
        .collect()
}

pub(super) fn duration(ms: u64) -> String {
    let seconds = ms / 1000;
    let minutes = seconds / 60;
    let hours = minutes / 60;
    if hours >= 24 {
        format!("{}d {}h", hours / 24, hours % 24)
    } else if hours > 0 {
        format!("{hours}h {}m", minutes % 60)
    } else if minutes > 0 {
        format!("{minutes}m {}s", seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

fn bytes(count: u64) -> String {
    if count < 1000 {
        return format!("{count} B");
    }
    let mut value = count as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        if value < 1000.0 {
            break;
        }
        value /= 1000.0;
        unit = next;
    }
    format!("{value:.2} {unit}")
}

pub(super) fn diagnostic_label(value: &str) -> &str {
    if crate::args::is_sensitive(value) {
        "<redacted>"
    } else {
        value
    }
}

// Terminal-safe names can collide with literal replacement characters.
pub(super) fn matches_label(node: &NodeView, value: &str) -> bool {
    node.name == value || (value.contains('�') && clean(&node.name) == value)
}

pub(super) fn label(nodes: &[NodeView], id: &NodeId) -> String {
    let Some(node) = nodes.iter().find(|n| n.id == *id) else {
        return clean(id.as_str());
    };
    let name = clean(&node.name);
    if nodes
        .iter()
        .any(|other| other.id != *id && matches_label(other, &name))
    {
        format!("{name} ({})", clean(&node.endpoint))
    } else {
        name
    }
}

fn traffic(text: &mut String, view: &ConnectionView) {
    if let Some(stats) = view.stats {
        writeln!(text, "  Download   {}", bytes(stats.downlink_bytes)).unwrap();
        writeln!(text, "  Upload     {}", bytes(stats.uplink_bytes)).unwrap();
    }
}

pub(super) fn color_enabled() -> bool {
    std::io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("TERM").as_deref() != Ok("dumb")
}

pub(super) fn success_dot(color: bool) -> &'static str {
    if color {
        "\x1b[32m●\x1b[0m"
    } else {
        "●"
    }
}

pub(super) fn status(
    view: &ConnectionView,
    portal: Option<&crate::portals::StatusPortal>,
    verbose: bool,
    color: bool,
    now: u64,
) -> String {
    let pending = if color { "\x1b[33m◌\x1b[0m" } else { "◌" };
    let (dot, title) = match view.stage {
        Stage::Connected => (success_dot(color), "Connected"),
        Stage::Disconnected => (if color { "\x1b[90m○\x1b[0m" } else { "○" }, "Disconnected"),
        Stage::Connecting => (pending, "Connecting"),
        Stage::Reconnecting => (pending, "Reconnecting"),
        Stage::WaitingForNetwork => (pending, "Waiting for network"),
        Stage::Disconnecting => (pending, "Disconnecting"),
    };
    let mut text = format!("{dot} {title}");
    if let Some(p) = portal {
        match view.stage {
            Stage::Disconnected => write!(text, "\n  Next connection: {} · {}", p.label, p.source),
            Stage::WaitingForNetwork => write!(text, " · {}", p.label),
            Stage::Disconnecting => write!(text, " from {}", p.label),
            _ => write!(text, " to {}", p.label),
        }
        .unwrap();
    }
    if view.stage == Stage::Connected {
        if let Some(since) = view.connected_since_ms {
            write!(text, " for {}", duration(now.saturating_sub(since))).unwrap();
        }
    }
    text.push('\n');
    if view.stage != Stage::Disconnected {
        if let Some(p) = portal {
            let protocol = clean(&p.node.protocol).to_ascii_uppercase();
            writeln!(text, "  {protocol} · {}", p.source).unwrap();
        } else if let Some(id) = &view.node_id {
            writeln!(text, "  Portal ID  {}", clean(id.as_str())).unwrap();
        }
        match view.mode {
            Some(RunMode::Proxy) => writeln!(text, "  Mode       Local proxy").unwrap(),
            Some(RunMode::Tun) if verbose => writeln!(text, "  Mode       TUN").unwrap(),
            _ => {}
        }
    }
    if let Some(phase) = view
        .phase
        .filter(|_| matches!(view.stage, Stage::Connecting | Stage::Reconnecting))
    {
        let step = match phase {
            ConnectPhase::PreparingConfig => "Preparing configuration",
            ConnectPhase::StartingCore => "Starting Xray",
            ConnectPhase::AwaitingReady => "Waiting for Xray",
            ConnectPhase::CommittingRoutes => "Configuring network routes",
        };
        writeln!(text, "  {step}…").unwrap();
    }
    if verbose {
        if view.stage == Stage::Connected {
            traffic(&mut text, view);
            if let Some(sample) = portal.and_then(|p| p.node.probe.as_ref()) {
                writeln!(text, "  Latency    {} (cached)", latency(sample.ttfb_ms)).unwrap();
            }
        }
        if let Some(p) = portal {
            if view.stage == Stage::Disconnected {
                writeln!(
                    text,
                    "  Protocol   {}",
                    clean(&p.node.protocol).to_ascii_uppercase()
                )
                .unwrap();
            }
            writeln!(text, "  Endpoint   {}", clean(&p.node.endpoint)).unwrap();
            writeln!(text, "  Portal ID  {}", clean(p.node.id.as_str())).unwrap();
        }
        if let Some(version) = view
            .datapath
            .version
            .as_deref()
            .and_then(|s| s.lines().next())
        {
            writeln!(text, "  Version    {}", clean(version)).unwrap();
        }
        if let Some(pid) = view.datapath.pid {
            writeln!(text, "  Xray PID   {pid}").unwrap();
        }
    }
    if let Some(error) = &view.last_error {
        writeln!(text, "  Last error: {}", clean(&error.message)).unwrap();
        if verbose {
            writeln!(text, "  Error code {}", error.code).unwrap();
        }
    }
    use tp_contract::model::KillSwitch;
    match view.kill_switch {
        KillSwitch::Armed if view.stage != Stage::Connected => text.push_str(
            "  Internet blocked by kill switch. Run `tp disconnect` to allow direct traffic.\n",
        ),
        KillSwitch::Unknown => text
            .push_str("  Kill switch unconfirmed. Run `tp disconnect` to allow direct traffic.\n"),
        KillSwitch::Armed => text.push_str("  Kill switch armed\n"),
        _ => {}
    }
    let hint = match view.stage {
        Stage::Disconnected if view.last_error.is_some() => {
            Some("Run `tp daemon logs 20` for details.")
        }
        Stage::Disconnected if portal.is_none() => Some("Run `tp portal list` to choose a portal."),
        Stage::Reconnecting if !view.kill_switch.requires_release() => {
            Some("Traffic may bypass the VPN while reconnecting.")
        }
        Stage::WaitingForNetwork => Some("Teleport will reconnect automatically."),
        _ => None,
    };
    if let Some(hint) = hint {
        writeln!(text, "  {hint}").unwrap();
    }
    text
}

pub(super) fn confirmation(view: &ConnectionView, nodes: &[NodeView], verbose: bool) -> String {
    let mut text = String::new();
    if view.stage == Stage::Disconnected {
        writeln!(text, "Disconnected").unwrap();
    } else {
        debug_assert_eq!(view.stage, Stage::Connected);
        let target = view
            .node_id
            .as_ref()
            .map(|id| label(nodes, id))
            .unwrap_or_else(|| "unknown portal".into());
        if view.mode == Some(RunMode::Proxy) {
            writeln!(text, "Local proxy connected to {target}").unwrap();
        } else {
            writeln!(text, "Connected to {target}").unwrap();
        }
        if verbose {
            if let Some(node) = nodes.iter().find(|n| Some(&n.id) == view.node_id.as_ref()) {
                writeln!(
                    text,
                    "  Protocol   {}",
                    clean(&node.protocol).to_ascii_uppercase()
                )
                .unwrap();
                writeln!(text, "  Endpoint   {}", clean(&node.endpoint)).unwrap();
            }
            if let Some(id) = &view.node_id {
                writeln!(text, "  Portal ID  {}", clean(id.as_str())).unwrap();
            }
            if let Some(pid) = view.datapath.pid {
                writeln!(text, "  Xray PID   {pid}").unwrap();
            }
            traffic(&mut text, view);
        }
    }
    if let Some(error) = &view.last_error {
        writeln!(text, "  Last error: {}", clean(&error.message)).unwrap();
    }
    text
}

pub(super) fn subscription_name(sub: &SubscriptionView) -> String {
    if sub.id.as_str() == "local" {
        return "Local file".into();
    }
    if let Some(title) = sub
        .profile_title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        return clean(title);
    }
    Url::parse(&sub.url)
        .ok()
        .and_then(|u| u.host_str().map(clean))
        .unwrap_or_else(|| "Subscription".into())
}

pub(super) fn latency(ms: Option<u32>) -> String {
    ms.map_or_else(|| "Failed".into(), |ms| format!("{ms} ms"))
}

pub(super) fn subscription_details(sub: &SubscriptionView, now: u64) -> String {
    let count = sub.node_count;
    let unit = if count == 1 { "portal" } else { "portals" };
    let mut text = format!("{}\n  {count} {unit}", subscription_name(sub));
    if let Some(at) = sub.fetched_at_ms {
        write!(text, " · updated {} ago", duration(now.saturating_sub(at))).unwrap();
    }
    writeln!(text).unwrap();
    if let Some(usage) = &sub.usage {
        let used = usage
            .used_bytes
            .and_then(|n| u64::try_from(n).ok())
            .map(bytes);
        let limit = usage
            .total_bytes
            .and_then(|n| u64::try_from(n).ok())
            .map(|n| if n == 0 { "Unlimited".into() } else { bytes(n) });
        match (used, limit) {
            (Some(used), Some(limit)) => writeln!(text, "  Usage      {used} / {limit}").unwrap(),
            (Some(used), None) => writeln!(text, "  Usage      {used}").unwrap(),
            (None, Some(limit)) => writeln!(text, "  Limit      {limit}").unwrap(),
            _ => {}
        }
        if let Some(time) = usage
            .expires_at_ms
            .and_then(|ms| i64::try_from(ms).ok())
            .and_then(chrono::DateTime::from_timestamp_millis)
        {
            writeln!(text, "  Expires    {}", time.format("%Y-%m-%d %H:%M UTC")).unwrap();
        }
    }
    if let Some(routing) = &sub.tcp_routing {
        let status = if routing.enabled { "on" } else { "off" };
        writeln!(
            text,
            "  Provider TCP routing   {status} ({} of {count} portals, next connection)",
            routing.portals
        )
        .unwrap();
        if let (Some(revision), Some(_)) = (sub.fetched_at_ms, &routing.direct) {
            writeln!(
                text,
                "  Revision   {revision} (use --revision {revision} to enable)"
            )
            .unwrap();
        }
        if routing.direct.is_none() {
            writeln!(
                text,
                "  Direct matches exceed the preview limit. Routing can only be turned off."
            )
            .unwrap();
        }
        for target in routing.direct.iter().flatten() {
            let label = if target.starts_with("domain:") {
                "Domain and subdomains"
            } else if target.starts_with("full:") {
                "Exact name"
            } else if target.starts_with("geosite:") {
                "GeoSite group"
            } else if target.starts_with("protocol:") {
                "Protocol"
            } else {
                "Name contains"
            };
            writeln!(
                text,
                "  Direct     {label} · {}",
                clean(
                    target
                        .split_once(':')
                        .map_or(target.as_str(), |(_, value)| value)
                )
            )
            .unwrap();
        }
    }
    writeln!(text, "  ID         {}", clean(sub.id.as_str())).unwrap();
    text
}

pub(super) fn portal_details(row: &crate::portals::PortalRow, now: u64) -> String {
    let node = &row.node;
    let mut text = format!(
        "{}\n  {} · {}\n",
        clean(&node.name),
        clean(&node.protocol).to_ascii_uppercase(),
        row.source_name
    );
    writeln!(text, "  Endpoint   {}", clean(&node.endpoint)).unwrap();
    if let Some(at) = row.latency_tested_at_ms {
        writeln!(
            text,
            "  Latency    {} · tested {} ago",
            latency(row.latency_ms),
            duration(now.saturating_sub(at))
        )
        .unwrap();
    } else {
        writeln!(text, "  Latency    No cached test").unwrap();
    }
    let connected = match row.connected {
        Some(true) => "Yes",
        Some(false) => "No",
        None => "Unknown",
    };
    writeln!(text, "  Connected  {connected}").unwrap();
    writeln!(text, "  ID         {}", clean(node.id.as_str())).unwrap();
    text
}

pub(super) fn subscription_list(
    subscriptions: &[SubscriptionView],
    verbose: bool,
    now: u64,
    columns: usize,
) -> String {
    if subscriptions.is_empty() {
        return "No subscriptions. Use `tp subscription add -` to read a URL from stdin.\n".into();
    }
    let mut rows = vec![vec![
        "SUBSCRIPTION".into(),
        "PORTALS".into(),
        "UPDATED".into(),
    ]];
    if verbose {
        rows[0].push("ID".into());
    }
    for sub in subscriptions {
        let age = sub.fetched_at_ms.map_or_else(
            || "never".into(),
            |ms| format!("{} ago", duration(now.saturating_sub(ms))),
        );
        let mut row = vec![subscription_name(sub), sub.node_count.to_string(), age];
        if verbose {
            row.push(clean(sub.id.as_str()));
        }
        rows.push(row);
    }
    table(&rows, columns)
}

pub(super) fn probe_results(
    nodes: &[NodeView],
    results: &[ProbeResult],
    verbose: bool,
    columns: usize,
) -> String {
    let mut header = vec!["PORTAL".into()];
    if verbose {
        header.push("ID".into());
    }
    header.push("LATENCY".into());
    let mut rows = vec![header];
    for result in results {
        let mut row = vec![label(nodes, &result.node_id)];
        if verbose {
            row.push(clean(result.node_id.as_str()));
        }
        let mut value = latency(result.ttfb_ms);
        if let Some(error) = &result.error {
            if verbose {
                write!(value, " [{}]", error.code).unwrap();
            }
            write!(value, " · {}", clean(&error.message)).unwrap();
        }
        row.push(value);
        if results.len() == 1 {
            return format!("{}\n", row.join(" · "));
        }
        rows.push(row);
    }
    table(&rows, columns)
}

pub(super) fn log_line(line: &tp_contract::model::LogLine, verbose: bool, now: u64) -> String {
    let time = if verbose {
        line.ts_ms.to_string()
    } else {
        format!("{} ago", duration(now.saturating_sub(line.ts_ms)))
    };
    format!(
        "{time:>12}  {:<5}  {}  {}",
        line.level.as_str().to_ascii_uppercase(),
        clean(&line.target),
        clean(&line.message)
    )
}

pub(super) fn columns() -> usize {
    terminal_size::terminal_size_of(std::io::stdout())
        .map_or(120, |(width, _)| usize::from(width.0))
}

pub(super) fn portal_list(
    portals: &[crate::portals::PortalRow],
    verbose: bool,
    columns: usize,
) -> String {
    if portals.is_empty() {
        return "No portals available. Use `tp portal add` or `tp subscription add`.\n".into();
    }
    let mut rows = vec![vec![
        "  NAME".to_string(),
        "PROTOCOL".into(),
        "SOURCE".into(),
        "LATENCY".into(),
    ]];
    if verbose {
        rows[0].extend(["ENDPOINT".into(), "ID".into()]);
    }
    for portal in portals {
        let node = &portal.node;
        let marker = if portal.connected == Some(true) {
            "●"
        } else {
            " "
        };
        let mut row = vec![
            format!("{marker} {}", clean(&node.name)),
            clean(&node.protocol).to_ascii_uppercase(),
            portal.source_name.clone(),
            portal
                .latency_tested_at_ms
                .map_or_else(|| "—".into(), |_| latency(portal.latency_ms)),
        ];
        if verbose {
            row.extend([clean(&node.endpoint), clean(node.id.as_str())]);
        }
        rows.push(row);
    }
    table(&rows, columns)
}

fn table(rows: &[Vec<String>], columns: usize) -> String {
    const GAP: usize = 2;
    let mut widths: Vec<_> = rows[0].iter().map(|cell| cell.width()).collect();
    let minimum = widths.iter().sum::<usize>() + GAP * (widths.len() - 1);
    let mut spare = columns.saturating_sub(minimum);
    // Reserve room for the details first. The last field needs no padding, and a long
    // verbose ID should never squeeze the preceding fields.
    let last = widths.len() - 1;
    for (i, width) in widths[..last].iter_mut().enumerate().rev() {
        let widest = rows
            .iter()
            .map(|row| row[i].width())
            .filter(|&w| w <= *width + spare)
            .max()
            .unwrap_or(*width);
        spare -= widest - *width;
        *width = widest;
    }

    let mut text = String::new();
    for row in rows {
        let mut start = 0;
        for (i, cell) in row.iter().enumerate() {
            text.push_str(cell);
            if i == last {
                break;
            }
            start += widths[i] + GAP;
            let used = cell.width();
            if used > widths[i] {
                // Keep names intact for exact selection. Continue under the next heading.
                text.push('\n');
                text.push_str(&" ".repeat(start));
            } else {
                text.push_str(&" ".repeat(widths[i] - used + GAP));
            }
        }
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbose_ids_do_not_squeeze_short_names() {
        let id = "x".repeat(35);
        let rows = [
            ["  NAME", "PROTOCOL", "SOURCE", "LATENCY", "ENDPOINT", "ID"],
            [
                "  Berlin",
                "VLESS",
                "Standalone",
                "42 ms",
                "127.0.0.1:443",
                &id,
            ],
        ]
        .map(|row| row.map(String::from).to_vec());
        let text = table(&rows, 80);
        assert!(text.contains("  Berlin  VLESS"));
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn long_portal_names_stay_copyable_and_columns_align() {
        let long = "● 🇨🇦 Тестовый маршрут через несколько городов — 東京 👩‍💻 02";
        let rows = [
            ["  NAME", "PROTOCOL", "SOURCE", "LATENCY"],
            ["  Paris", "VLESS", "Standalone", "42 ms"],
            [long, "TROJAN", "Standalone", "105 ms"],
        ]
        .map(|row| row.map(String::from).to_vec());
        for columns in [80, 120] {
            let text = table(&rows, columns);
            assert!(text.contains(long));
            assert!(text.lines().all(|l| l.width() <= columns));
            let offset = |field: &str| {
                text.lines()
                    .find_map(|line| line.split_once(field))
                    .unwrap()
                    .0
                    .width()
            };
            assert_eq!(offset("PROTOCOL"), offset("TROJAN"));
            assert_eq!(offset("SOURCE"), offset("Standalone"));
            assert_eq!(offset("LATENCY"), offset("105 ms"));
            assert_eq!(text.lines().count(), if columns == 80 { 4 } else { 3 });
        }
    }
}
