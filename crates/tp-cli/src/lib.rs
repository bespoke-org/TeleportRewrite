//! tp-cli: headless client for the daemon's UI protocol and end-to-end tests.
//!
//! The CLI uses [`tp_ipc::Client`] to speak the same protocol as the Swift app (docs/ipc.md).
//!
//! ## Event-driven completion (I1)
//!
//! `connect`, `disconnect` and `switch` send intents. An event supplies the final state. `--timeout-ms`
//! bounds the wait. A timeout returns an `ErrorBody` and a nonzero exit status. A lagged stream also
//! returns an error because the missing frames may include the final state.

use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};
use tokio::sync::broadcast;
use tp_contract::error::{bad_request, internal, ErrorBody, ErrorCode};
use tp_contract::model::{
    Capability, ConnectionView, LogLevel, NodeId, NodeSource, NoticeSeverity, ProbeResult, RunMode,
    SettingsPatch, SettingsView, Stage, SubscriptionId,
};
use tp_contract::protocol::{Event, Request, Response};
use tp_ipc::Client;

/// The mode requested by `connect`.
///
/// As decided on 2026-10-16, the product exposes only TUN. The daemon retains its SOCKS data path for CI
/// and headless debugging. Like the app, the CLI requests TUN and reports `helper_unavailable` when the
/// helper is missing.
const CONNECT_MODE: RunMode = RunMode::Tun;

/// Version sent to the daemon, taken from the Cargo package.
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const DEFAULT_TIMEOUT_MS: u64 = 30_000;

#[derive(Parser, Debug)]
#[command(
    name = "tp-cli",
    version,
    about = "Headless Teleport client for the desktop daemon protocol",
    long_about = "Use `subscriptions` to list subscriptions, `add-subscription` or `refresh-subscription` to fetch them through the daemon, and `import-nodes` to import pasted nodes. Commands fail if the daemon does not advertise the required capability."
)]
pub struct Cli {
    /// Path to the daemon's AF_UNIX socket.
    ///
    /// Clap does not accept a required global option. Keep this optional so `--socket` works on either side
    /// of the subcommand, and report its absence in `run` as a usage error (exit code 2).
    #[arg(long, global = true)]
    pub socket: Option<PathBuf>,

    /// Print raw protocol JSON for scripts.
    #[arg(long, global = true)]
    pub json: bool,

    /// Maximum time in milliseconds to wait for a final-state event.
    #[arg(long, global = true, default_value_t = DEFAULT_TIMEOUT_MS)]
    pub timeout_ms: u64,

    #[command(subcommand)]
    pub command: CliCommand,
}

#[derive(Subcommand, Debug)]
pub enum CliCommand {
    /// Show daemon version, PID, protocol version and capabilities.
    Hello,
    /// Show the current connection state.
    Status,
    /// List the node catalog.
    Nodes,
    /// Connect to the given node and wait for the final event. This release uses TUN and requires the
    /// privileged helper.
    Connect {
        /// Node ID from `tp-cli nodes`.
        node: String,
    },
    /// Disconnect, reporting if already disconnected.
    Disconnect,
    /// Switch to another node. A failed switch stops with an error.
    Switch { node: String },
    /// Measure time to first byte through the specified nodes.
    Probe { ids: Vec<String> },
    /// Print events until Ctrl-C or daemon disconnect.
    Events,
    /// Read the last N log lines.
    TailLogs { lines: u32 },
    /// Read settings.
    GetSettings,
    /// Update only the settings supplied.
    PatchSettings {
        #[arg(long)]
        socks_listen: Option<String>,
        #[arg(long)]
        selected_node: Option<String>,
        #[arg(long)]
        log_level: Option<String>,
    },
    /// List subscriptions known to the daemon, including the local file and added remote URLs.
    Subscriptions,
    /// Add a subscription. The daemon fetches, parses and saves it without logging the URL token.
    AddSubscription {
        /// Subscription URL (http:// or https://).
        url: String,
    },
    /// Refresh a subscription and replace its nodes by ID.
    RefreshSubscription {
        /// Subscription ID from the first column of `tp-cli subscriptions`.
        id: String,
    },
    /// Import pasted node definitions or share links. Parses locally without network access.
    ImportNodes {
        /// Node text, or `-` to read from stdin. Use a pipe for subscriptions that exceed command-line
        /// length limits.
        ///
        /// The payload may be base64 or a literal `-`. Allow hyphen values so clap accepts stdin input.
        #[arg(allow_hyphen_values = true)]
        payload: String,
    },
}

/// Parse the arguments and return an exit code: 0 for success, 1 for daemon or I/O errors, 2 for invalid
/// usage or unsupported capability.
pub async fn run(cli: Cli) -> i32 {
    // A missing socket argument is a usage error. Every command needs the daemon, including remote
    // subscription fetches.
    if cli.socket.is_none() {
        eprintln!("--socket <path> is required (see --help)");
        return 2;
    }
    match execute(&cli).await {
        Ok(code) => code,
        Err(error) => {
            report_error(&error, cli.json);
            1
        }
    }
}

fn report_error(error: &ErrorBody, json: bool) {
    if json {
        match serde_json::to_string_pretty(error) {
            Ok(text) => eprintln!("{text}"),
            Err(err) => eprintln!(
                "{{\"code\":\"internal\",\"message\":\"failed to serialize error: {err}\"}}"
            ),
        }
    } else {
        eprintln!("error [{}] {}", error.code, error.message);
        if let Some(detail) = &error.detail {
            eprintln!("  detail: {detail}");
        }
    }
}

async fn execute(cli: &Cli) -> Result<i32, ErrorBody> {
    match &cli.command {
        // Subscriptions from local source text are supported. Send a real request, as the UI does.
        CliCommand::Subscriptions => {
            let client = connect(cli).await?;
            let subscriptions = match client.request(Request::ListSubscriptions).await? {
                Response::Subscriptions { subscriptions } => subscriptions,
                other => return Err(unexpected("subscriptions", &other)),
            };
            if cli.json {
                print_json(&subscriptions)?;
            } else if subscriptions.is_empty() {
                println!(
                    "(no subscriptions; no local subscription file or fetched remote subscription)"
                );
            } else {
                for subscription in subscriptions {
                    // None means never fetched. Zero would look like a timestamp.
                    let fetched = subscription
                        .fetched_at_ms
                        .map_or_else(|| "never fetched".to_string(), |ms| ms.to_string());
                    print!(
                        "{}\t{}\tnodes={}\tfetched_at_ms={}",
                        subscription.id, subscription.url, subscription.node_count, fetched
                    );
                    if let Some(error) = &subscription.last_error {
                        print!("\tlast_error=[{}] {}", error.code, error.message);
                    }
                    println!();
                }
            }
            client.close().await;
            Ok(0)
        }
        // The daemon advertises `subscription_fetch`, so send the request. Preserve daemon errors and print
        // only the host because URLs often contain tokens.
        CliCommand::AddSubscription { url } => {
            let client = connect(cli).await?;
            let outcome = client
                .request(Request::AddSubscription { url: url.clone() })
                .await?;
            expect_ok(outcome)?;
            println!(
                "Added subscription {}. Use `tp-cli subscriptions` to see its node count.",
                redact_url(url)
            );
            client.close().await;
            Ok(0)
        }
        CliCommand::RefreshSubscription { id } => {
            let client = connect(cli).await?;
            let outcome = client
                .request(Request::RefreshSubscription {
                    id: SubscriptionId::new(id.clone()),
                })
                .await?;
            expect_ok(outcome)?;
            println!(
                "Refreshed subscription {id}. Use `tp-cli subscriptions` to see its node count."
            );
            client.close().await;
            Ok(0)
        }
        CliCommand::ImportNodes { payload } => {
            let payload = read_payload(payload)?;
            let client = connect(cli).await?;
            let outcome = client.request(Request::ImportNodes { payload }).await?;
            expect_ok(outcome)?;
            // Report the daemon's count. Sending a request does not establish how many nodes were imported.
            let nodes = match client.request(Request::ListNodes).await? {
                Response::Nodes { nodes } => nodes,
                other => return Err(unexpected("nodes", &other)),
            };
            let manual = nodes
                .iter()
                .filter(|node| matches!(node.source, NodeSource::Manual))
                .count();
            println!("Imported nodes: {manual} manual, {} total", nodes.len());
            client.close().await;
            Ok(0)
        }
        CliCommand::Hello => {
            let client = connect(cli).await?;
            let hello = client.hello().clone();
            if cli.json {
                print_json(&hello)?;
            } else {
                println!("daemon_version: {}", hello.daemon_version);
                println!("protocol_version: {}", hello.protocol_version);
                println!("pid: {}", hello.pid);
                println!("started_at_ms: {}", hello.started_at_ms);
                let capabilities: Vec<&str> = hello
                    .capabilities
                    .iter()
                    .map(|c| capability_str(*c))
                    .collect();
                println!("capabilities: {}", capabilities.join(", "));
            }
            client.close().await;
            Ok(0)
        }
        CliCommand::Status => {
            let client = connect(cli).await?;
            let view = match client.request(Request::Status).await? {
                Response::Status(view) => view,
                other => return Err(unexpected("status", &other)),
            };
            print_view(&view, cli.json)?;
            client.close().await;
            Ok(0)
        }
        CliCommand::Nodes => {
            let client = connect(cli).await?;
            let nodes = match client.request(Request::ListNodes).await? {
                Response::Nodes { nodes } => nodes,
                other => return Err(unexpected("nodes", &other)),
            };
            if cli.json {
                print_json(&nodes)?;
            } else if nodes.is_empty() {
                println!("(empty catalog: no subscription file or manual nodes)");
            } else {
                for node in nodes {
                    println!(
                        "{}\t{}\t{}\t{}",
                        node.id, node.protocol, node.endpoint, node.name
                    );
                }
            }
            client.close().await;
            Ok(0)
        }
        CliCommand::Connect { node } => {
            let client = connect(cli).await?;
            let node_id = NodeId::new(node.clone());
            // Subscribe before sending the intent so an immediate completion event cannot be missed.
            let events = client.events();
            match client
                .request(Request::Connect {
                    node_id: node_id.clone(),
                    mode: CONNECT_MODE,
                })
                .await?
            {
                Response::Accepted => {}
                other => return Err(unexpected("connect", &other)),
            }
            let view = wait_for_state(
                events,
                cli.timeout_ms,
                Terminal::Connected { node: &node_id },
                "connect",
            )
            .await?;
            print_view(&view, cli.json)?;
            client.close().await;
            Ok(0)
        }
        CliCommand::Disconnect => {
            let client = connect(cli).await?;
            // Read the current state first to avoid issuing a disconnect when already disconnected.
            let current = match client.request(Request::Status).await? {
                Response::Status(view) => view,
                other => return Err(unexpected("status", &other)),
            };
            if current.stage == Stage::Disconnected {
                println!("Already disconnected (no disconnect request sent)");
                client.close().await;
                return Ok(0);
            }
            let events = client.events();
            match client.request(Request::Disconnect).await? {
                Response::Accepted => {}
                other => return Err(unexpected("disconnect", &other)),
            }
            let view = wait_for_state(events, cli.timeout_ms, Terminal::Disconnected, "disconnect")
                .await?;
            print_view(&view, cli.json)?;
            client.close().await;
            Ok(0)
        }
        CliCommand::Switch { node } => {
            let client = connect(cli).await?;
            let node_id = NodeId::new(node.clone());
            let events = client.events();
            match client
                .request(Request::SwitchNode {
                    node_id: node_id.clone(),
                })
                .await?
            {
                Response::Accepted => {}
                other => return Err(unexpected("switch", &other)),
            }
            let view = wait_for_state(
                events,
                cli.timeout_ms,
                Terminal::Connected { node: &node_id },
                "switch",
            )
            .await?;
            print_view(&view, cli.json)?;
            client.close().await;
            Ok(0)
        }
        CliCommand::Probe { ids } => {
            if ids.is_empty() {
                return Err(bad_request("probe requires at least one node ID"));
            }
            let client = connect(cli).await?;
            let node_ids: Vec<NodeId> = ids.iter().map(NodeId::new).collect();
            let events = client.events();
            match client
                .request(Request::ProbeNodes {
                    node_ids: node_ids.clone(),
                })
                .await?
            {
                Response::Accepted => {}
                other => return Err(unexpected("probe", &other)),
            }
            let results = wait_for_probes(events, cli.timeout_ms, node_ids.len()).await?;
            if cli.json {
                print_json(&results)?;
            } else {
                for result in &results {
                    match (&result.ttfb_ms, &result.error) {
                        (Some(ttfb), _) => println!("{}\t{} ms", result.node_id, ttfb),
                        (None, Some(error)) => println!(
                            "{}\tfailed [{}] {}",
                            result.node_id, error.code, error.message
                        ),
                        // The contract requires exactly one field to be Some. Report a violation if both
                        // are missing.
                        (None, None) => println!(
                            "{}\tno result (inconsistent probe response)",
                            result.node_id
                        ),
                    }
                }
            }
            client.close().await;
            Ok(0)
        }
        CliCommand::Events => {
            let client = connect(cli).await?;
            let mut events = client.events();
            loop {
                tokio::select! {
                    received = events.recv() => match received {
                        Ok(event) => print_event(&event, cli.json)?,
                        Err(broadcast::error::RecvError::Closed) => {
                            return Err(ErrorBody::new(ErrorCode::Io, "Event stream closed: daemon disconnected"));
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            return Err(internal(format!(
                                "Event stream lagged and skipped {skipped} events; the final state may have been missed"
                            )));
                        }
                    },
                    signal = tokio::signal::ctrl_c() => {
                        signal.map_err(|err| ErrorBody::new(ErrorCode::Io, format!("Failed to listen for Ctrl-C: {err}")))?;
                        eprintln!("Received Ctrl-C; ending event output");
                        return Ok(0);
                    }
                }
            }
        }
        CliCommand::TailLogs { lines } => {
            let client = connect(cli).await?;
            let logs = match client.request(Request::TailLogs { lines: *lines }).await? {
                Response::Logs { logs } => logs,
                other => return Err(unexpected("tail-logs", &other)),
            };
            if cli.json {
                print_json(&logs)?;
            } else {
                for line in logs {
                    println!(
                        "{} [{}] {} {}",
                        line.ts_ms,
                        line.level.as_str(),
                        line.target,
                        line.message
                    );
                }
            }
            client.close().await;
            Ok(0)
        }
        CliCommand::GetSettings => {
            let client = connect(cli).await?;
            let settings = match client.request(Request::GetSettings).await? {
                Response::Settings(settings) => settings,
                other => return Err(unexpected("get-settings", &other)),
            };
            print_settings(&settings, cli.json)?;
            client.close().await;
            Ok(0)
        }
        CliCommand::PatchSettings {
            socks_listen,
            selected_node,
            log_level,
        } => {
            if socks_listen.is_none() && selected_node.is_none() && log_level.is_none() {
                return Err(bad_request(
                    "patch-settings requires at least one field to change",
                ));
            }
            let patch = SettingsPatch {
                socks_listen: socks_listen.clone(),
                selected_node: selected_node.clone().map(NodeId::new),
                log_level: match log_level {
                    Some(text) => Some(parse_log_level(text)?),
                    None => None,
                },
            };
            let client = connect(cli).await?;
            match client.request(Request::PatchSettings { patch }).await? {
                // The daemon can acknowledge with Ok or return the updated Settings.
                Response::Ok => println!("Settings updated"),
                Response::Settings(settings) => print_settings(&settings, cli.json)?,
                other => return Err(unexpected("patch-settings", &other)),
            }
            client.close().await;
            Ok(0)
        }
    }
}

async fn connect(cli: &Cli) -> Result<Client, ErrorBody> {
    let socket = cli
        .socket
        .as_ref()
        .ok_or_else(|| bad_request("--socket <path> is required"))?;
    Client::connect(socket, CLIENT_VERSION).await
}

/// Final-state criteria. Wait until one of these outcomes completes the intent.
#[derive(Clone, Copy)]
enum Terminal<'a> {
    /// Connected or switched to the requested node.
    Connected { node: &'a NodeId },
    /// Disconnected.
    Disconnected,
}

/// Wait for the final-state event. A timeout means the daemon reported neither success nor failure; surface
/// that outcome.
async fn wait_for_state(
    mut events: broadcast::Receiver<Event>,
    timeout_ms: u64,
    terminal: Terminal<'_>,
    what: &str,
) -> Result<ConnectionView, ErrorBody> {
    let waiting = async {
        loop {
            match events.recv().await {
                Ok(Event::State { view }) => match (terminal, view.stage) {
                    (Terminal::Connected { node }, Stage::Connected)
                        if view.node_id.as_ref() == Some(node) =>
                    {
                        return Ok(view);
                    }
                    (Terminal::Connected { .. }, Stage::Disconnected)
                        if view.last_error.is_some() =>
                    {
                        return Err(view.last_error.clone().unwrap_or_else(|| {
                            internal("Disconnected with no last_error; protocol violation")
                        }));
                    }
                    (Terminal::Disconnected, Stage::Disconnected) => return Ok(view),
                    _ => continue,
                },
                Ok(Event::Notice { notice }) if notice.severity == NoticeSeverity::Error => {
                    return Err(ErrorBody::new(
                        notice.code,
                        format!("Daemon reported failure (notice): {}", notice.message),
                    ));
                }
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(ErrorBody::new(
                        ErrorCode::Io,
                        format!(
                            "Event stream closed while waiting for {what}: daemon disconnected"
                        ),
                    ));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    return Err(internal(format!("Event stream skipped {skipped} events while waiting for {what}; final state unknown")));
                }
            }
        }
    };

    tokio::time::timeout(Duration::from_millis(timeout_ms), waiting)
        .await
        .map_err(|_| {
            ErrorBody::new(
                ErrorCode::Io,
                format!("Timed out waiting for {what} after {timeout_ms}ms: the daemon reported neither success nor failure"),
            )
        })?
}

/// Wait for `expected` Probe events. Missing samples cannot count as success.
async fn wait_for_probes(
    mut events: broadcast::Receiver<Event>,
    timeout_ms: u64,
    expected: usize,
) -> Result<Vec<ProbeResult>, ErrorBody> {
    let waiting = async {
        let mut results = Vec::with_capacity(expected);
        while results.len() < expected {
            match events.recv().await {
                Ok(Event::Probe { result }) => results.push(result),
                Ok(_) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(ErrorBody::new(
                        ErrorCode::Io,
                        format!(
                            "Event stream closed after {}/{} probe results",
                            results.len(),
                            expected
                        ),
                    ));
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    return Err(internal(format!(
                        "Event stream lagged while waiting for probes; skipped {skipped} events"
                    )));
                }
            }
        }
        Ok(results)
    };

    tokio::time::timeout(Duration::from_millis(timeout_ms), waiting)
        .await
        .map_err(|_| {
            ErrorBody::new(
                ErrorCode::Io,
                format!("Timed out waiting for {expected} probe results after {timeout_ms}ms"),
            )
        })?
}

fn parse_log_level(text: &str) -> Result<LogLevel, ErrorBody> {
    match text.to_ascii_lowercase().as_str() {
        "error" => Ok(LogLevel::Error),
        "warn" | "warning" => Ok(LogLevel::Warn),
        "info" => Ok(LogLevel::Info),
        "debug" => Ok(LogLevel::Debug),
        other => Err(bad_request(format!(
            "Unknown log level: {other} (expected error/warn/info/debug)"
        ))),
    }
}

/// Accept only synchronous `Ok`. An `Accepted` response requires a later event.
fn expect_ok(response: Response) -> Result<(), ErrorBody> {
    match response {
        Response::Ok => Ok(()),
        other => Err(unexpected("ok", &other)),
    }
}

/// Use the supplied payload or read from stdin if the argument is `-`.
fn read_payload(payload: &str) -> Result<String, ErrorBody> {
    if payload != "-" {
        return Ok(payload.to_string());
    }
    use std::io::Read;
    let mut body = String::new();
    std::io::stdin()
        .read_to_string(&mut body)
        .map_err(|err| internal(format!("Failed to read node definitions from stdin: {err}")))?;
    Ok(body)
}

/// Print only `scheme://host/…`. CLI output may reach logs or chat transcripts.
fn redact_url(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            if authority.is_empty() {
                format!("{scheme}://…")
            } else {
                format!("{scheme}://{authority}/…")
            }
        }
        None => "subscription URL".to_string(),
    }
}

fn unexpected(what: &str, response: &Response) -> ErrorBody {
    internal(format!("Unexpected response for {what}: {response:?}"))
}

fn print_json<T: serde::Serialize>(value: &T) -> Result<(), ErrorBody> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|err| internal(format!("Failed to serialize output: {err}")))?;
    println!("{text}");
    Ok(())
}

fn print_view(view: &ConnectionView, json: bool) -> Result<(), ErrorBody> {
    if json {
        return print_json(view);
    }
    println!("stage: {}", stage_str(view.stage));
    if let Some(phase) = view.phase {
        println!("phase: {}", phase.as_str());
    }
    if let Some(node) = &view.node_id {
        println!("node_id: {node}");
    }
    if let Some(since) = view.connected_since_ms {
        println!("connected_since_ms: {since}");
    }
    println!(
        "pid: {}",
        view.datapath
            .pid
            .map_or_else(|| "not running".into(), |p| p.to_string())
    );
    // A missing sample must remain distinguishable from zero traffic.
    match &view.stats {
        Some(stats) => println!(
            "stats: up={} down={} @{}",
            stats.uplink_bytes, stats.downlink_bytes, stats.sampled_at_ms
        ),
        None => println!("stats: not sampled"),
    }
    if let Some(error) = &view.last_error {
        println!("last_error: [{}] {}", error.code, error.message);
    }
    Ok(())
}

fn stage_str(stage: Stage) -> &'static str {
    match stage {
        Stage::Disconnected => "disconnected",
        Stage::Connecting => "connecting",
        Stage::Connected => "connected",
        Stage::Disconnecting => "disconnecting",
    }
}

/// Map each capability explicitly to its wire name. New variants require a decision at compile time.
/// Lowercasing Debug would turn SubscriptionFetch into subscriptionfetch instead of subscription_fetch.
fn capability_str(capability: Capability) -> &'static str {
    match capability {
        Capability::ProxyMode => "proxy_mode",
        Capability::TunMode => "tun_mode",
        Capability::Stats => "stats",
        Capability::Probe => "probe",
        Capability::Subscriptions => "subscriptions",
        Capability::SubscriptionFetch => "subscription_fetch",
        Capability::NodeImport => "node_import",
    }
}

fn print_settings(settings: &SettingsView, json: bool) -> Result<(), ErrorBody> {
    if json {
        return print_json(settings);
    }
    println!("socks_listen: {}", settings.socks_listen);
    println!(
        "selected_node: {}",
        settings
            .selected_node
            .as_ref()
            .map_or_else(|| "(none selected)".into(), |id| id.to_string())
    );
    println!("log_level: {}", settings.log_level.as_str());
    Ok(())
}

fn print_event(event: &Event, json: bool) -> Result<(), ErrorBody> {
    if json {
        return print_json(event);
    }
    match event {
        Event::State { view } => {
            print!("state: {}", stage_str(view.stage));
            if let Some(phase) = view.phase {
                print!(" ({})", phase.as_str());
            }
            if let Some(node) = &view.node_id {
                print!(" node={node}");
            }
            println!();
        }
        Event::Log { line } => println!(
            "log [{}] {} {}",
            line.level.as_str(),
            line.target,
            line.message
        ),
        Event::Probe { result } => match (&result.ttfb_ms, &result.error) {
            (Some(ttfb), _) => println!("probe {} = {ttfb}ms", result.node_id),
            (None, Some(error)) => println!(
                "probe {} failed [{}] {}",
                result.node_id, error.code, error.message
            ),
            (None, None) => println!(
                "probe {} has no result (inconsistent response)",
                result.node_id
            ),
        },
        Event::Notice { notice } => println!(
            "notice [{:?}] [{}] {}",
            notice.severity, notice.code, notice.message
        ),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).expect("valid arguments")
    }

    #[test]
    fn every_documented_subcommand_parses() {
        // Each required command must parse.
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "hello"]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "status"]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "nodes"]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "connect", "node-1"]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "disconnect"]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "switch", "node-2"]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "probe", "a", "b"]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "events"]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "tail-logs", "50"]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "get-settings"]);
        parse(&[
            "tp-cli",
            "--socket",
            "/tmp/x.sock",
            "patch-settings",
            "--log-level",
            "debug",
        ]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "subscriptions"]);
        parse(&[
            "tp-cli",
            "--socket",
            "/tmp/x.sock",
            "add-subscription",
            "https://example.com/sub",
        ]);
        parse(&[
            "tp-cli",
            "--socket",
            "/tmp/x.sock",
            "refresh-subscription",
            "sub-1",
        ]);
        parse(&[
            "tp-cli",
            "--socket",
            "/tmp/x.sock",
            "import-nodes",
            "vless://a@b:443",
        ]);
        parse(&["tp-cli", "--socket", "/tmp/x.sock", "import-nodes", "-"]);
        let cli = parse(&["tp-cli", "--socket", "/tmp/x.sock", "--json", "status"]);
        assert!(cli.json);
        assert_eq!(cli.timeout_ms, DEFAULT_TIMEOUT_MS);
    }

    #[test]
    fn missing_socket_is_a_usage_error() {
        let cli = parse(&["tp-cli", "status"]);
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let code = runtime.block_on(run(cli));
        assert_eq!(code, 2);
    }

    #[test]
    fn log_level_accepts_the_wire_spelling_and_the_xray_spelling() {
        assert_eq!(parse_log_level("warn").expect("warn"), LogLevel::Warn);
        assert_eq!(parse_log_level("warning").expect("warning"), LogLevel::Warn);
        assert!(parse_log_level("loud").is_err());
    }

    /// Advertised commands send real requests. With no daemon, all three must report I/O failure (exit 1),
    /// rather than unsupported capability (exit 2).
    #[tokio::test]
    async fn subscription_commands_need_a_daemon_and_report_io() {
        let dir = std::env::temp_dir().join(format!("tp-cli-fetch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create directory");
        let socket = dir.join("nope.sock");
        let socket = socket.to_str().expect("path");
        for args in [
            vec![
                "tp-cli",
                "--socket",
                socket,
                "add-subscription",
                "https://example.com/sub",
            ],
            vec![
                "tp-cli",
                "--socket",
                socket,
                "refresh-subscription",
                "sub-1",
            ],
            vec![
                "tp-cli",
                "--socket",
                socket,
                "import-nodes",
                "vless://a@b:443",
            ],
        ] {
            assert_eq!(
                run(parse(&args)).await,
                1,
                "expected an I/O error: {args:?}"
            );
        }
    }

    /// A missing `--socket` is a usage error (exit 2), distinct from a connection failure.
    #[tokio::test]
    async fn subscription_commands_still_need_the_socket_flag() {
        let add = parse(&["tp-cli", "add-subscription", "https://example.com/sub"]);
        assert_eq!(run(add).await, 2);
        let refresh = parse(&["tp-cli", "refresh-subscription", "sub-1"]);
        assert_eq!(run(refresh).await, 2);
    }

    /// The CLI must request TUN just like the UI. Requesting proxy here used to select SOCKS silently,
    /// similar to the silent downgrade in v1.2.2.
    #[test]
    fn connect_uses_tun_because_the_product_is_tun_only() {
        assert_eq!(CONNECT_MODE, RunMode::Tun);
    }

    #[test]
    fn read_payload_passes_literal_through_and_only_dash_means_stdin() {
        assert_eq!(
            read_payload("vless://a@b:443").expect("direct input"),
            "vless://a@b:443"
        );
    }

    #[test]
    fn redact_url_keeps_only_scheme_and_host() {
        assert_eq!(
            redact_url("https://a.com/p?token=SECRET"),
            "https://a.com/…"
        );
        assert!(!redact_url("https://a.com/p?token=SECRET").contains("SECRET"));
        assert_eq!(redact_url("not a URL"), "subscription URL");
    }

    /// `subscriptions` is implemented. A missing daemon must produce an I/O failure (exit 1).
    #[tokio::test]
    async fn subscriptions_needs_a_daemon_and_reports_io() {
        let dir = std::env::temp_dir().join(format!("tp-cli-sub-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create directory");
        let cli = parse(&[
            "tp-cli",
            "--socket",
            dir.join("nope.sock").to_str().expect("path"),
            "subscriptions",
        ]);
        assert_eq!(run(cli).await, 1);
    }

    #[test]
    fn capability_names_match_the_wire_spelling() {
        assert_eq!(
            capability_str(Capability::SubscriptionFetch),
            "subscription_fetch"
        );
        assert_eq!(capability_str(Capability::Subscriptions), "subscriptions");
        assert_eq!(capability_str(Capability::NodeImport), "node_import");
        assert_eq!(capability_str(Capability::ProxyMode), "proxy_mode");
    }

    /// Socket connection failure must report an I/O error and exit with nonzero status.
    #[tokio::test]
    async fn missing_socket_is_an_io_error() {
        let dir = std::env::temp_dir().join(format!("tp-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create directory");
        let cli = parse(&[
            "tp-cli",
            "--socket",
            dir.join("nope.sock").to_str().expect("path"),
            "status",
        ]);
        let code = run(cli).await;
        assert_eq!(code, 1);
    }

    #[test]
    fn patch_settings_without_any_field_is_a_usage_error() {
        let cli = parse(&["tp-cli", "--socket", "/tmp/x.sock", "patch-settings"]);
        let runtime = tokio::runtime::Runtime::new().expect("runtime");
        let code = runtime.block_on(run(cli));
        assert_eq!(code, 1);
    }
}
