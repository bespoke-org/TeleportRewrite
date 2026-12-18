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
    columns: usize,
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
        let rows = [
            ["  NAME", "PROTOCOL", "SOURCE", "LATENCY", "ENDPOINT", "ID"]
                .map(String::from)
                .to_vec(),
            [
                "  Berlin",
                "VLESS",
                "Standalone",
                "42 ms",
                "127.0.0.1:443",
                &"x".repeat(35),
            ]
            .map(String::from)
            .to_vec(),
        ];
        let text = table(&rows, 80);
        assert!(text.contains("  Berlin  VLESS"));
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn long_portal_names_stay_copyable_and_columns_align() {
        let long = "● 🇨🇦 Тестовый маршрут через несколько городов — 東京 👩‍💻 02";
        let rows = [
            vec![
                "  NAME".into(),
                "PROTOCOL".into(),
                "SOURCE".into(),
                "LATENCY".into(),
            ],
            vec![
                "  Paris".into(),
                "VLESS".into(),
                "Standalone".into(),
                "42 ms".into(),
            ],
            vec![
                long.into(),
                "TROJAN".into(),
                "Standalone".into(),
                "105 ms".into(),
            ],
        ];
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
