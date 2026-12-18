//! tp-cli: headless client for the daemon's UI protocol and end-to-end tests.
//!
//! The CLI uses [`tp_ipc::Client`] to speak the same protocol as the Swift app (docs/ipc.md).
//!
//! ## Event-driven completion (I1)
//!
//! `connect`, `disconnect` and `switch` send intents. An event supplies the final state. `--timeout-ms`
//! bounds the wait. A timeout returns an `ErrorBody` and a nonzero exit status. A lagged stream also
//! returns an error because the missing frames may include the final state.

use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Parser, Subcommand};
use tokio::sync::broadcast;
use tp_contract::error::{bad_request, conflict, internal, unsupported, ErrorBody, ErrorCode};
use tp_contract::model::{
    Capability, ConnectionView, LogLevel, NodeId, NoticeSeverity, ProbeResult, RunMode,
    SettingsPatch, SettingsView, Stage, SubscriptionId, Topic, ALL_TOPICS,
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
#[command(name = "tp", version, about = "Manage the Teleport VPN")]
pub struct Cli {
    /// Unix socket path. Defaults to the menu bar app's daemon on macOS. Required elsewhere.
    #[arg(long, global = true, value_name = "PATH")]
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
    /// Show the current connection state.
    Status,
    /// Connect the VPN through a portal. Requires the privileged helper.
    Connect {
        /// Portal ID from `tp portal list`.
        portal: String,
    },
    /// Switch the VPN to another portal. A failed switch can leave you disconnected.
    Switch {
        /// Portal ID from `tp portal list`.
        portal: String,
    },
    /// Disconnect the VPN.
    Disconnect,
    /// List, add, test or delete portals.
    #[command(subcommand)]
    Portal(PortalCommand),
    /// List, add, refresh or delete subscriptions.
    #[command(subcommand)]
    Subscription(SubscriptionCommand),
    /// Read or update settings.
    #[command(subcommand)]
    Settings(SettingsCommand),
    /// Show daemon version, PID, protocol version and capabilities.
    Info,
    /// Read the last N log lines.
    Logs { lines: u32 },
    /// Print events until Ctrl-C or daemon disconnect.
    Events,
}

#[derive(Subcommand, Debug)]
pub enum PortalCommand {
    /// List available portals and their IDs.
    List,
    /// Add standalone portals from share links or configuration text.
    Add {
        /// Portal definitions, or `-` to read from stdin.
        #[arg(allow_hyphen_values = true)]
        payload: String,
    },
    /// Measure latency by sending a request through each specified portal.
    Test {
        /// Portal IDs from `tp portal list`.
        ids: Vec<String>,
    },
    /// Delete one standalone portal by ID.
    Delete { id: String },
}

#[derive(Subcommand, Debug)]
pub enum SubscriptionCommand {
    /// List subscriptions and their IDs.
    List,
    /// Fetch and save a subscription.
    Add {
        /// HTTP or HTTPS subscription URL, or `-` to read it from stdin.
        url: String,
    },
    /// Refresh a remote subscription and replace its cached portals.
    Refresh {
        /// Subscription ID from `tp subscription list`.
        id: String,
    },
    /// Delete a remote subscription and its cached portals.
    Delete { id: String },
}

#[derive(Subcommand, Debug)]
pub enum SettingsCommand {
    /// Read settings.
    Get,
    /// Update only the settings supplied.
    Set {
        #[arg(long)]
        socks_listen: Option<String>,
        #[arg(long)]
        selected_node: Option<String>,
        #[arg(long)]
        log_level: Option<String>,
    },
}

/// Parse the arguments and return an exit code: 0 for success, 1 for daemon or I/O errors, 2 for invalid
/// usage or unsupported capability.
pub async fn run(cli: Cli) -> i32 {
    #[cfg(not(target_os = "macos"))]
    if cli.socket.is_none() {
        eprintln!("--socket <path> is required (see --help)");
        return 2;
    }
    let json = cli.json;
    match execute(cli).await {
        Ok(()) => 0,
        Err(error) => {
            report_error(&error, json);
            match error.code {
                ErrorCode::Unsupported => 2,
                _ => 1,
            }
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

async fn execute(cli: Cli) -> Result<(), ErrorBody> {
    // Each command finishes local input before opening its one daemon connection.
    let topics: &[Topic] = match cli.command {
        CliCommand::Connect { .. } | CliCommand::Switch { .. } | CliCommand::Disconnect => {
            &[Topic::State, Topic::Notice]
        }
        CliCommand::Portal(PortalCommand::Test { .. }) => &[Topic::Probe],
        CliCommand::Events => &ALL_TOPICS,
        _ => &[],
    };
    let open = |required| connect(cli.socket.as_deref(), required, topics);
    let client;
    match cli.command {
        CliCommand::Subscription(SubscriptionCommand::List) => {
            client = open(Some(Capability::Subscriptions)).await?;
            let subscriptions = match client.request(Request::ListSubscriptions).await? {
                Response::Subscriptions { subscriptions } => subscriptions,
                _ => return Err(unexpected("subscription list")),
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
        }
        CliCommand::Subscription(SubscriptionCommand::Add { mut url }) => {
            read_payload(&mut url)?;
            client = open(Some(Capability::SubscriptionFetch)).await?;
            let reply = client.request(Request::AddSubscription { url }).await?;
            let Response::SubscriptionAdded { id } = &reply else {
                return Err(unexpected("subscription add"));
            };
            if cli.json {
                print_json(&reply)?;
            } else {
                println!("Added subscription {id}.");
            }
        }
        CliCommand::Subscription(SubscriptionCommand::Refresh { id }) => {
            client = open(Some(Capability::SubscriptionFetch)).await?;
            let outcome = client
                .request(Request::RefreshSubscription {
                    id: SubscriptionId::new(id.clone()),
                })
                .await?;
            expect_ok(outcome)?;
            println!(
                "Refreshed subscription {id}. Use `tp subscription list` to see its portal count."
            );
        }
        CliCommand::Portal(PortalCommand::Delete { id }) => {
            client = open(Some(Capability::PortalDeletion)).await?;
            let node_id = NodeId::new(id);
            expect_ok(client.request(Request::DeleteNode { node_id }).await?)?;
            if cli.json {
                print_json(&Response::Ok)?;
            }
        }
        CliCommand::Subscription(SubscriptionCommand::Delete { id }) => {
            client = open(Some(Capability::PortalDeletion)).await?;
            let id = SubscriptionId::new(id);
            expect_ok(client.request(Request::DeleteSubscription { id }).await?)?;
            if cli.json {
                print_json(&Response::Ok)?;
            }
        }
        CliCommand::Portal(PortalCommand::Add { mut payload }) => {
            read_payload(&mut payload)?;
            client = open(Some(Capability::NodeImport)).await?;
            let reply = client.request(Request::ImportNodes { payload }).await?;
            let Response::NodesImported { ids } = &reply else {
                return Err(unexpected("portal add"));
            };
            if cli.json {
                print_json(&reply)?;
            } else {
                println!("New portals added: {}", ids.len());
            }
        }
        CliCommand::Info => {
            client = open(None).await?;
            let hello = client.hello();
            if cli.json {
                print_json(hello)?;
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
        }
        CliCommand::Status => {
            client = open(None).await?;
            let view = status(&client).await?;
            print_view(&view, cli.json)?;
        }
        CliCommand::Portal(PortalCommand::List) => {
            client = open(None).await?;
            let nodes = match client.request(Request::ListNodes { source: None }).await? {
                Response::Nodes { nodes } => nodes,
                _ => return Err(unexpected("portal list")),
            };
            if cli.json {
                print_json(&nodes)?;
            } else if nodes.is_empty() {
                println!("(no portals available)");
            } else {
                for node in nodes {
                    println!(
                        "{}\t{}\t{}\t{}",
                        node.id, node.protocol, node.endpoint, node.name
                    );
                }
            }
        }
        CliCommand::Connect { ref portal } | CliCommand::Switch { ref portal } => {
            client = open(Some(Capability::TunMode)).await?;
            let node_id = NodeId::new(portal.as_str());
            let request = if matches!(cli.command, CliCommand::Connect { .. }) {
                Request::Connect {
                    node_id,
                    mode: CONNECT_MODE,
                }
            } else {
                Request::SwitchNode { node_id }
            };
            let view = change_connection(&client, request, cli.timeout_ms).await?;
            print_view(&view, cli.json)?;
        }
        CliCommand::Disconnect => {
            client = open(None).await?;
            // Read the current state first to avoid issuing a disconnect when already disconnected.
            let current = status(&client).await?;
            if current.stage == Stage::Disconnected {
                println!("Already disconnected (no disconnect request sent)");
            } else {
                let view = change_connection(&client, Request::Disconnect, cli.timeout_ms).await?;
                print_view(&view, cli.json)?;
            }
        }
        CliCommand::Portal(PortalCommand::Test { ids }) => {
            if ids.is_empty() {
                return Err(bad_request("portal test requires at least one portal ID"));
            }
            client = open(Some(Capability::Probe)).await?;
            let node_ids: Vec<NodeId> = ids.into_iter().map(NodeId::new).collect();
            let events = submit(
                &client,
                Request::ProbeNodes {
                    node_ids: node_ids.clone(),
                },
                "portal test",
            )
            .await?;
            let results = wait_for_probes(events, cli.timeout_ms, node_ids).await?;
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
        }
        CliCommand::Events => {
            client = open(None).await?;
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
                        break;
                    }
                }
            }
        }
        CliCommand::Logs { lines } => {
            client = open(None).await?;
            let logs = match client.request(Request::TailLogs { lines }).await? {
                Response::Logs { logs } => logs,
                _ => return Err(unexpected("logs")),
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
        }
        CliCommand::Settings(SettingsCommand::Get) => {
            client = open(None).await?;
            let settings = match client.request(Request::GetSettings).await? {
                Response::Settings(settings) => settings,
                _ => return Err(unexpected("settings get")),
            };
            print_settings(&settings, cli.json)?;
        }
        CliCommand::Settings(SettingsCommand::Set {
            socks_listen,
            selected_node,
            log_level,
        }) => {
            if socks_listen.is_none() && selected_node.is_none() && log_level.is_none() {
                return Err(bad_request(
                    "settings set requires at least one field to change",
                ));
            }
            let log_level = log_level.as_deref().map(parse_log_level).transpose()?;
            client = open(None).await?;
            let patch = SettingsPatch {
                socks_listen,
                selected_node: selected_node.map(NodeId::new),
                log_level,
            };
            expect_ok(client.request(Request::PatchSettings { patch }).await?)?;
            println!("Settings updated");
        }
    }
    client.close().await;
    Ok(())
}

async fn status(client: &Client) -> Result<ConnectionView, ErrorBody> {
    match client.request(Request::Status).await? {
        Response::Status(view) => Ok(view),
        _ => Err(unexpected("status")),
    }
}

// Subscribe before submission so an immediate completion event cannot be missed.
async fn submit(
    client: &Client,
    request: Request,
    action: &str,
) -> Result<broadcast::Receiver<Event>, ErrorBody> {
    let events = client.events();
    match client.request(request).await? {
        Response::Accepted => Ok(events),
        _ => Err(unexpected(action)),
    }
}

#[cfg(target_os = "macos")]
async fn connect_managed(
    socket: std::io::Result<PathBuf>,
    topics: &[Topic],
) -> Result<Client, ErrorBody> {
    const HINT: &str = "Open Teleport or specify a daemon with --socket <path>.";
    let path = socket.map_err(|e| ErrorBody::new(ErrorCode::Io, format!("{e}. {HINT}")))?;
    Client::connect_with_topics(&path, CLIENT_VERSION, topics)
        .await
        .map_err(|mut error| {
            if error.code == ErrorCode::Io {
                error.message.push_str(". ");
                error.message.push_str(HINT);
            }
            error
        })
}

async fn connect(
    socket: Option<&Path>,
    required: Option<Capability>,
    topics: &[Topic],
) -> Result<Client, ErrorBody> {
    let client = match socket {
        Some(path) => Client::connect_with_topics(path, CLIENT_VERSION, topics).await?,
        #[cfg(target_os = "macos")]
        None => connect_managed(tp_ipc::service_socket(), topics).await?,
        #[cfg(not(target_os = "macos"))]
        None => return Err(bad_request("--socket <path> is required")),
    };
    let Some(required) = required else {
        return Ok(client);
    };
    if !client.hello().capabilities.contains(&required) {
        return Err(unsupported(format!(
            "The daemon does not support {}",
            capability_str(required)
        )));
    }
    Ok(client)
}

/// Acceptance starts the deadline. The daemon reports completion on the shared event stream.
async fn change_connection(
    client: &Client,
    request: Request,
    timeout_ms: u64,
) -> Result<ConnectionView, ErrorBody> {
    let (what, target) = match &request {
        Request::Connect { node_id, .. } => ("connect", Some(node_id.clone())),
        Request::SwitchNode { node_id } => ("switch", Some(node_id.clone())),
        Request::Disconnect => ("disconnect", None),
        _ => return Err(internal("Expected a connection command")),
    };
    // Connect is accepted while still idle. Switch requires an existing session.
    let mut started = matches!(request, Request::SwitchNode { .. });
    let mut events = submit(client, request, what).await?;
    let waiting = async {
        loop {
            match events.recv().await {
                Ok(Event::State { mut view }) => {
                    if view.stage == Stage::Connecting && view.node_id == target {
                        started = true;
                    }
                    // An idle event can already be queued when the command is accepted.
                    if target.is_some()
                        && view.stage == Stage::Disconnected
                        && view.last_error.is_none()
                    {
                        if !started {
                            continue;
                        }
                        view = status(client).await?;
                    }
                    match (&target, view.stage) {
                        (None, Stage::Disconnected) => return Ok(view),
                        (Some(_), Stage::Connected) if view.node_id == target => {
                            if view.mode != Some(CONNECT_MODE) {
                                return Err(conflict("The destination is connected without a VPN"));
                            }
                            return Ok(view);
                        }
                        (Some(_), Stage::Disconnected) => {
                            return Err(view.last_error.unwrap_or_else(|| {
                                conflict(format!("Disconnected before {what} completed"))
                            }))
                        }
                        _ => continue,
                    }
                }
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

/// Other clients and the scheduler share the event stream. Count each requested ID once.
async fn wait_for_probes(
    mut events: broadcast::Receiver<Event>,
    timeout_ms: u64,
    mut pending: Vec<NodeId>,
) -> Result<Vec<ProbeResult>, ErrorBody> {
    let expected = pending.len();
    let waiting = async {
        let mut results = Vec::with_capacity(expected);
        while results.len() < expected {
            match events.recv().await {
                Ok(Event::Probe { result }) => {
                    if let Some(index) = pending.iter().position(|id| id == &result.node_id) {
                        pending.swap_remove(index);
                        results.push(result);
                    }
                }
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
        _ => Err(unexpected("ok")),
    }
}

/// Use the supplied payload or read from stdin if the argument is `-`.
fn read_payload(payload: &mut String) -> Result<(), ErrorBody> {
    use std::io::Read;
    if payload == "-" {
        payload.clear();
        std::io::stdin()
            .read_to_string(payload)
            .map_err(|err| internal(format!("Failed to read from stdin: {err}")))?;
    }
    Ok(())
}

fn unexpected(what: &str) -> ErrorBody {
    internal(format!("Unexpected response for {what}"))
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
    println!("stage: {}", view.stage.as_str());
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

/// Map each capability explicitly to its wire name. New variants require a decision at compile time.
/// Lowercasing Debug would turn SubscriptionFetch into subscriptionfetch instead of subscription_fetch.
fn capability_str(capability: Capability) -> &'static str {
    match capability {
        Capability::ProxyMode => "proxy_mode",
        Capability::TunMode => "tun_mode",
        Capability::Stats => "stats",
        Capability::Probe => "probe",
        Capability::ProbeCache => "probe_cache",
        Capability::Subscriptions => "subscriptions",
        Capability::SubscriptionFetch => "subscription_fetch",
        Capability::NodeImport => "node_import",
        Capability::PortalDeletion => "portal_deletion",
        Capability::PortalSharing => "portal_sharing",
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
            print!("state: {}", view.stage.as_str());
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

    #[tokio::test]
    async fn probe_ignores_unrelated_and_repeated_samples() {
        let (tx, rx) = broadcast::channel(8);
        for id in ["other", "b", "b", "a"] {
            tx.send(Event::Probe {
                result: ProbeResult::measured(NodeId::new(id), 10, 1),
            })
            .unwrap();
        }
        let results = wait_for_probes(rx, 100, vec![NodeId::new("a"), NodeId::new("b")])
            .await
            .unwrap();
        assert_eq!(results[0].node_id.as_str(), "b");
        assert_eq!(results[1].node_id.as_str(), "a");
    }

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(args).expect("valid arguments")
    }

    #[test]
    fn every_documented_subcommand_parses() {
        parse(&["tp", "info"]);
        parse(&["tp", "status"]);
        parse(&["tp", "connect", "node-1"]);
        parse(&["tp", "disconnect"]);
        parse(&["tp", "switch", "node-2"]);
        parse(&["tp", "events"]);
        parse(&["tp", "logs", "50"]);
        parse(&["tp", "settings", "get"]);
        parse(&["tp", "settings", "set", "--log-level", "debug"]);
        parse(&["tp", "subscription", "list"]);
        parse(&["tp", "subscription", "add", "https://example.invalid/sub"]);
        parse(&["tp", "subscription", "add", "-"]);
        parse(&["tp", "subscription", "refresh", "sub-1"]);
        parse(&["tp", "subscription", "delete", "sub-1"]);
        parse(&["tp", "portal", "list"]);
        parse(&["tp", "portal", "add", "vless://a@b:443"]);
        parse(&["tp", "portal", "add", "-"]);
        parse(&["tp", "portal", "delete", "node-1"]);
        parse(&["tp", "portal", "test", "a", "b"]);
    }

    #[test]
    fn global_options_work_across_command_groups() {
        let cli = parse(&["tp", "--socket", "/tmp/x.sock", "portal", "--json", "list"]);
        assert_eq!(cli.socket.as_deref(), Some(Path::new("/tmp/x.sock")));
        assert!(cli.json);
        assert_eq!(cli.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert!(matches!(
            cli.command,
            CliCommand::Portal(PortalCommand::List)
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn managed_socket_matches_the_user_temporary_directory() {
        let output = std::process::Command::new("getconf")
            .arg("DARWIN_USER_TEMP_DIR")
            .output()
            .unwrap();
        assert!(output.status.success());
        let directory = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            tp_ipc::service_socket().unwrap(),
            PathBuf::from(directory.trim_end()).join("dev.bespoke.teleport.sock")
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn managed_socket_errors_explain_how_to_recover() {
        for socket in [
            Err(std::io::Error::other("directory unavailable")),
            Ok(std::env::temp_dir().join(format!("tp-cli-missing-{}.sock", std::process::id()))),
        ] {
            let error = connect_managed(socket, &[]).await.err().unwrap();
            assert_eq!(error.code, ErrorCode::Io);
            assert!(error.message.contains("Open Teleport"));
            assert!(error.message.contains("--socket"));
        }
    }

    #[test]
    fn log_level_accepts_the_wire_spelling_and_the_xray_spelling() {
        assert_eq!(parse_log_level("warn").expect("warn"), LogLevel::Warn);
        assert_eq!(parse_log_level("warning").expect("warning"), LogLevel::Warn);
        assert!(parse_log_level("loud").is_err());
    }

    async fn handshake(
        server: &tp_ipc::Server,
        capabilities: Vec<Capability>,
    ) -> tp_ipc::Connection {
        use tp_contract::model::DaemonHello;
        use tp_contract::protocol::{Frame, Outcome};

        let mut conn = server.accept().await.unwrap();
        let Frame::Request {
            id,
            request: Request::Hello { .. },
        } = conn.next_frame().await.unwrap()
        else {
            panic!("expected hello")
        };
        let hello = DaemonHello {
            daemon_version: "test".into(),
            protocol_version: tp_contract::PROTOCOL_VERSION,
            capabilities,
            pid: 1,
            started_at_ms: 1,
        };
        conn.send(Frame::response(id, Outcome::ok(Response::Hello(hello))))
            .await
            .unwrap();
        conn
    }

    async fn subscription(conn: &mut tp_ipc::Connection) -> Vec<Topic> {
        use tp_contract::protocol::{Frame, Outcome};

        let Frame::Request {
            id,
            request: Request::Subscribe { topics },
        } = conn.next_frame().await.unwrap()
        else {
            panic!("expected subscribe")
        };
        let reply = Response::Subscribed {
            topics: topics.clone(),
        };
        conn.send(Frame::response(id, Outcome::ok(reply)))
            .await
            .unwrap();
        topics
    }

    #[tokio::test]
    async fn probe_subscribes_only_to_results_before_submission() {
        use tp_contract::protocol::{Frame, Outcome};

        let dir = std::env::temp_dir().join(format!("tp-cli-burst-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
        let mut cli = parse(&["tp", "portal", "test", "target", "--timeout-ms", "1000"]);
        cli.socket = Some(server.path().to_owned());
        let daemon = async {
            let mut conn = handshake(&server, vec![Capability::Probe]).await;
            assert_eq!(subscription(&mut conn).await, [Topic::Probe]);
            let Frame::Request {
                id,
                request: Request::ProbeNodes { node_ids },
            } = conn.next_frame().await.unwrap()
            else {
                panic!("expected probe")
            };
            // An immediate result may arrive before the acceptance reply.
            let result = ProbeResult::measured(node_ids[0].clone(), 42, 1);
            conn.send(Frame::event(1, Event::Probe { result }))
                .await
                .unwrap();
            conn.send(Frame::response(id, Outcome::ok(Response::Accepted)))
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(execute(cli), daemon);
        std::fs::remove_dir_all(dir).unwrap();
        result.unwrap();
    }

    #[tokio::test]
    async fn clean_disconnect_requires_an_active_attempt_and_a_fresh_status() {
        use tp_contract::protocol::{Frame, Outcome};

        let dir = std::env::temp_dir().join(format!("tp-cli-switch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
        for (action, outcome) in [
            ("switch", None),
            ("switch", Some(RunMode::Tun)),
            ("switch", Some(RunMode::Proxy)),
            ("connect", None),
            ("connect", Some(RunMode::Tun)),
            ("connect", Some(RunMode::Proxy)),
        ] {
            let cancelled = outcome.is_none();
            let mut cli = parse(&["tp", action, "b", "--timeout-ms", "1000"]);
            cli.socket = Some(server.path().to_owned());
            let daemon = async {
                let mut conn = handshake(&server, vec![Capability::TunMode]).await;
                assert_eq!(subscription(&mut conn).await, [Topic::State, Topic::Notice]);
                let Frame::Request { id, request } = conn.next_frame().await.unwrap() else {
                    panic!("expected command")
                };
                let node_id = match request {
                    Request::SwitchNode { node_id } | Request::Connect { node_id, .. } => node_id,
                    _ => panic!("expected connect or switch"),
                };
                conn.send(Frame::response(id, Outcome::ok(Response::Accepted)))
                    .await
                    .unwrap();
                let idle = ConnectionView::default();
                let starting = ConnectionView {
                    stage: Stage::Connecting,
                    node_id: Some(node_id),
                    mode: Some(RunMode::Tun),
                    ..Default::default()
                };
                let connected = ConnectionView {
                    stage: Stage::Connected,
                    mode: outcome,
                    ..starting.clone()
                };
                let views = match (action, cancelled) {
                    ("connect", false) => vec![idle.clone(), starting.clone(), connected.clone()],
                    ("connect", true) => vec![idle.clone(), starting.clone(), idle.clone()],
                    _ => vec![idle.clone()],
                };
                for (index, view) in views.into_iter().enumerate() {
                    conn.send(Frame::event(index as u64 + 1, Event::State { view }))
                        .await
                        .unwrap();
                }
                if action == "connect" && !cancelled {
                    // Ignore the old idle event before startup, even if a status would still be idle.
                    assert!(conn.next_frame().await.is_err());
                    return;
                }
                let Frame::Request {
                    id,
                    request: Request::Status,
                } = conn.next_frame().await.unwrap()
                else {
                    panic!("expected status")
                };
                let current = match outcome {
                    None => idle,
                    Some(RunMode::Tun) => starting,
                    Some(RunMode::Proxy) => connected.clone(),
                };
                conn.send(Frame::response(id, Outcome::ok(Response::Status(current))))
                    .await
                    .unwrap();
                if outcome == Some(RunMode::Tun) {
                    conn.send(Frame::event(2, Event::State { view: connected }))
                        .await
                        .unwrap();
                }
            };
            let (result, ()) = tokio::join!(execute(cli), daemon);
            if outcome != Some(RunMode::Tun) {
                assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
            } else {
                result.unwrap();
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn unsupported_commands_stop_after_handshake_and_exit_with_two() {
        let dir = std::env::temp_dir().join(format!("tp-cli-caps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
        let commands: &[&[&str]] = &[
            &["tp", "connect", "a"],
            &["tp", "switch", "b"],
            &["tp", "portal", "test", "a"],
            &["tp", "subscription", "list"],
            &["tp", "subscription", "add", "https://example.com/sub"],
            &["tp", "subscription", "refresh", "sub-1"],
            &["tp", "portal", "add", "vless://a@b:443"],
            &["tp", "portal", "delete", "a"],
            &["tp", "subscription", "delete", "sub-1"],
        ];
        for args in commands {
            let mut cli = parse(args);
            cli.socket = Some(dir.join("missing.sock"));
            assert_eq!(run(cli).await, 1, "expected I/O failure for {args:?}");

            let mut cli = parse(args);
            cli.socket = Some(server.path().to_owned());
            let handshake = async {
                let mut conn = handshake(&server, vec![]).await;
                if matches!(
                    *args,
                    ["tp", "connect" | "switch", ..] | ["tp", "portal", "test", ..]
                ) {
                    subscription(&mut conn).await;
                }
                assert!(
                    conn.next_frame().await.is_err(),
                    "unexpected command {args:?}"
                );
            };
            let (code, ()) = tokio::join!(run(cli), handshake);
            assert_eq!(code, 2, "expected unsupported capability for {args:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(target_os = "macos"))]
    /// A missing `--socket` is a usage error (exit 2), distinct from a connection failure.
    #[tokio::test]
    async fn missing_socket_is_a_usage_error() {
        assert_eq!(run(parse(&["tp", "status"])).await, 2);
        let add = parse(&["tp", "subscription", "add", "https://example.com/sub"]);
        assert_eq!(run(add).await, 2);
        let refresh = parse(&["tp", "subscription", "refresh", "sub-1"]);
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
        let mut payload = String::from("vless://a@b:443");
        read_payload(&mut payload).unwrap();
        assert_eq!(payload, "vless://a@b:443");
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

    #[tokio::test]
    async fn explicit_socket_before_or_after_command_never_falls_back() {
        let path =
            std::env::temp_dir().join(format!("tp-cli-override-{}.sock", std::process::id()));
        let path = path.to_str().unwrap();
        for args in [
            ["tp", "--socket", path, "status"],
            ["tp", "status", "--socket", path],
        ] {
            let error = execute(parse(&args)).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::Io);
            assert!(error.message.contains(path));
            assert!(!error.message.contains("Open Teleport"));
            assert_eq!(run(parse(&args)).await, 1);
        }
    }

    #[tokio::test]
    async fn local_input_errors_take_precedence_over_a_missing_socket() {
        let path = std::env::temp_dir().join(format!("tp-cli-missing-{}.sock", std::process::id()));
        for args in [
            &["settings", "set"][..],
            &["settings", "set", "--log-level", "loud"],
            &["portal", "test"],
        ] {
            let args = [&["tp", "--socket", path.to_str().unwrap()][..], args].concat();
            assert_eq!(
                execute(parse(&args)).await.unwrap_err().code,
                ErrorCode::InvalidRequest
            );
            assert_eq!(run(parse(&args)).await, 1);
        }
    }
}
