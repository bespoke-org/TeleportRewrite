use std::collections::HashMap;
use std::fmt::Write;

use tp_contract::model::{
    ConnectionView, NodeId, NodeSource, NodeView, ProbeResult, RunMode, Stage, SubscriptionView,
};
use unicode_width::UnicodeWidthStr;
use url::Url;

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

pub(super) fn label(nodes: &[NodeView], id: &NodeId) -> String {
    let Some(node) = nodes.iter().find(|n| n.id == *id) else {
        return clean(id.as_str());
    };
    if nodes
        .iter()
        .any(|other| other.id != *id && other.name == node.name)
    {
        format!("{} ({})", clean(&node.name), clean(&node.endpoint))
    } else {
        clean(&node.name)
    }
}

pub(super) fn connection(
    view: &ConnectionView,
    nodes: &[NodeView],
    verbose: bool,
    now: u64,
) -> String {
    let state = match view.stage {
        Stage::Disconnected => "Disconnected",
        Stage::Connecting => "Connecting to",
        Stage::WaitingForNetwork => "Waiting for network to reconnect to",
        Stage::Reconnecting => "Reconnecting to",
        Stage::Connected => "Connected to",
        Stage::Disconnecting => "Disconnecting from",
    };
    let mut text = String::new();
    if view.stage == Stage::Disconnected {
        writeln!(text, "{state}").unwrap();
    } else {
        let target = view
            .node_id
            .as_ref()
            .map(|id| label(nodes, id))
            .unwrap_or_else(|| "unknown portal".into());
        writeln!(text, "{state} {target}").unwrap();
        if view.mode == Some(RunMode::Proxy) {
            writeln!(text, "  Mode       Local proxy").unwrap();
        }
        if let Some(node) = nodes.iter().find(|n| Some(&n.id) == view.node_id.as_ref()) {
            writeln!(
                text,
                "  Protocol   {}",
                clean(&node.protocol).to_ascii_uppercase()
            )
            .unwrap();
        }
    }
    if view.stage == Stage::Connected {
        if let Some(since) = view.connected_since_ms {
            writeln!(text, "  Duration   {}", duration(now.saturating_sub(since))).unwrap();
        }
        if let Some(stats) = view.stats {
            writeln!(text, "  Download   {}", bytes(stats.downlink_bytes)).unwrap();
            writeln!(text, "  Upload     {}", bytes(stats.uplink_bytes)).unwrap();
        } else {
            writeln!(text, "  Traffic    Not sampled").unwrap();
        }
    }
    if let Some(error) = &view.last_error {
        writeln!(
            text,
            "  Last error [{}] {}",
            error.code,
            clean(&error.message)
        )
        .unwrap();
    }
    if verbose {
        if let Some(id) = &view.node_id {
            writeln!(text, "  Portal ID  {}", clean(id.as_str())).unwrap();
        }
        if let Some(phase) = view.phase {
            writeln!(text, "  Phase      {}", phase.as_str()).unwrap();
        }
        if let Some(pid) = view.datapath.pid {
            writeln!(text, "  Xray PID   {pid}").unwrap();
        }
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

pub(super) fn latency(sample: Option<&ProbeResult>) -> String {
    match sample {
        Some(result) => result
            .ttfb_ms
            .map_or_else(|| "Failed".into(), |ms| format!("{ms} ms")),
        None => "—".into(),
    }
}

pub(super) fn portal_list(
    nodes: &[NodeView],
    active: Option<&NodeId>,
    subscriptions: &[SubscriptionView],
    samples: &HashMap<NodeId, ProbeResult>,
    verbose: bool,
) -> String {
    if nodes.is_empty() {
        return "No portals available. Use `tp portal add` or `tp subscription add`.\n".into();
    }
    let titles: HashMap<_, _> = subscriptions
        .iter()
        .map(|s| (&s.id, subscription_name(s)))
        .collect();
    let mut rows = vec![vec![
        "  NAME".to_string(),
        "PROTOCOL".into(),
        "SOURCE".into(),
        "LATENCY".into(),
    ]];
    if verbose {
        rows[0].extend(["ENDPOINT".into(), "ID".into()]);
    }
    for node in nodes {
        let marker = if active == Some(&node.id) { "●" } else { " " };
        let source = match &node.source {
            Some(NodeSource::Subscription { id }) => titles
                .get(id)
                .cloned()
                .unwrap_or_else(|| "Subscription".into()),
            _ => "Standalone".into(),
        };
        let mut row = vec![
            format!("{marker} {}", clean(&node.name)),
            clean(&node.protocol).to_ascii_uppercase(),
            source,
            latency(samples.get(&node.id)),
        ];
        if verbose {
            row.extend([clean(&node.endpoint), clean(node.id.as_str())]);
        }
        rows.push(row);
    }
    table(&rows)
}

fn table(rows: &[Vec<String>]) -> String {
    let mut widths = vec![0; rows[0].len()];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.width().min(40));
        }
    }
    let mut text = String::new();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            text.push_str(cell);
            if i + 1 < row.len() {
                text.push_str(&" ".repeat(widths[i].saturating_sub(cell.width()) + 2));
            }
        }
        text.push('\n');
    }
    text
}
