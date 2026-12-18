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
use std::time::{Duration, SystemTime};

use clap::{Parser, Subcommand};
use completion::{CompletionCommand, Live};
use tokio::sync::broadcast;
use tp_contract::error::{bad_request, conflict, internal, unsupported, ErrorBody, ErrorCode};
use tp_contract::model::{
    timestamp_ms, Capability, ConnectionView, LogLevel, NodeId, NodeView, NoticeSeverity,
    ProbeResult, RunMode, SettingsPatch, Stage, SubscriptionId, Topic, ALL_TOPICS,
};
use tp_contract::protocol::{Event, Request, Response};
use tp_ipc::Client;

mod completion;
mod doctor;
mod output;
mod portals;
mod subscriptions;

/// The mode requested by `connect`.
///
/// As decided on 2026-10-16, the product exposes only TUN. The daemon retains its SOCKS data path for CI
/// and headless debugging. Like the app, the CLI requests TUN and reports `helper_unavailable` when the
/// helper is missing.
const CONNECT_MODE: RunMode = RunMode::Tun;

/// Version sent to the daemon, taken from the Cargo package.
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
// Once a change succeeds, a slow catalog must not delay confirmation indefinitely.
const LABEL_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Parser, Debug)]
#[command(
    name = "tp",
    version,
    about = "Teleport CLI for humans and agents",
    after_help = "Examples:
  tp portal add - < portals.txt
  tp subscription add - < subscription-url.txt
  tp portal search Berlin
  tp portal show Berlin
  tp connect Berlin
  tp switch \"New York\"
  tp status
  tp disconnect
  tp doctor

Run tp <command> --help for details."
)]
pub struct Cli {
    /// Daemon socket (required outside macOS).
    #[arg(long, global = true, display_order = 100, value_name = "PATH")]
    pub socket: Option<PathBuf>,

    /// Print JSON for scripts.
    #[arg(long, global = true, display_order = 101)]
    pub json: bool,

    /// Show IDs and technical details.
    #[arg(short, long, global = true, display_order = 102)]
    pub verbose: bool,

    /// Timeout for connection changes, tests, doctor and quiet status.
    #[arg(long, global = true, display_order = 103, value_name = "MS", default_value_t = DEFAULT_TIMEOUT_MS)]
    pub timeout_ms: u64,

    #[command(subcommand)]
    pub command: CliCommand,
}

#[derive(Subcommand, Debug)]
pub enum CliCommand {
    /// Show the connection and current portal.
    ///
    /// Use --verbose for cached latency and connection details. This never starts a test.
    Status {
        /// Print nothing. Exit 0 if connected, 1 otherwise, or 2 if status is unavailable.
        #[arg(short, long)]
        quiet: bool,
    },
    /// Connect to a portal or use the saved selection.
    ///
    /// Changes system routing. Omit the portal to use the one saved in settings.
    #[command(
        after_help = "Examples:\n  tp connect\n  tp connect \"New York\"\n  tp connect --id <id>"
    )]
    Connect {
        /// Exact name or ID from tp portal list --verbose.
        #[arg(conflicts_with = "id", add = Live::Portal)]
        portal: Option<String>,
        /// Select by ID when names repeat.
        #[arg(long, add = Live::PortalId)]
        id: Option<String>,
    },
    /// Switch the active VPN to another portal.
    ///
    /// This interrupts the current tunnel. A failed switch can leave you disconnected.
    #[command(after_help = "Examples:\n  tp switch Berlin\n  tp switch --id <id>")]
    Switch {
        /// Exact name or ID from tp portal list --verbose.
        #[arg(required_unless_present = "id", conflicts_with = "id", add = Live::Portal)]
        portal: Option<String>,
        /// Select by ID when names repeat.
        #[arg(long, add = Live::PortalId)]
        id: Option<String>,
    },
    /// Disconnect the VPN and stop automatic reconnection.
    Disconnect,
    /// Check local VPN components without connecting or contacting providers.
    Doctor,
    /// Find, inspect, add, test or delete portals.
    #[command(subcommand)]
    Portal(PortalCommand),
    /// Inspect, add, refresh or delete subscriptions.
    #[command(subcommand)]
    Subscription(SubscriptionCommand),
    /// Read or update settings.
    #[command(subcommand)]
    Settings(SettingsCommand),
    /// Generate shell completions for tp.
    #[command(subcommand)]
    Completion(CompletionCommand),
    /// Inspect the background service.
    #[command(subcommand)]
    Daemon(DaemonCommand),
}

#[derive(Subcommand, Debug)]
pub enum DaemonCommand {
    /// Show daemon version and uptime. Use --verbose for capabilities and process details.
    Info,
    /// Read recent daemon and Xray logs.
    Logs {
        /// Number of recent lines to show.
        #[arg(default_value_t = 50)]
        lines: u32,
    },
    /// Stream events until Ctrl-C. Use --json for one JSON object per line.
    Events,
}

#[derive(Subcommand, Debug)]
pub enum PortalCommand {
    /// List portals and cached latency. Use --verbose for IDs and endpoints.
    List(PortalFilters),
    /// Find portals by part of a name or source, ignoring case.
    #[command(
        after_help = "Examples:\n  tp portal search berlin\n  tp portal search vpn --sort latency --limit 5"
    )]
    Search {
        /// Text or emoji to find.
        #[arg(value_parser = clap::builder::NonEmptyStringValueParser::new())]
        query: String,
        #[command(flatten)]
        filters: PortalFilters,
    },
    /// Show a portal, its endpoint, connection state and last cached test.
    Show {
        /// Exact portal name or ID.
        #[arg(required_unless_present = "id", conflicts_with = "id", add = Live::Portal)]
        portal: Option<String>,
        /// Select by ID only.
        #[arg(long, add = Live::PortalId)]
        id: Option<String>,
    },
    /// Add standalone portals from links or a configuration.
    #[command(after_help = "Example:\n  tp portal add - < portals.txt")]
    Add {
        /// Links or configuration text. Use - for stdin to keep secrets out of shell history.
        payload: String,
    },
    /// Measure latency through one or more portals.
    ///
    /// Contacts each portal directly, even with the VPN active. Providers can see your
    /// network's public IP. Use tp portal list for cached measurements.
    #[command(
        after_help = "Examples:\n  tp portal test Berlin \"New York\"\n  tp portal test --id <id> <id>"
    )]
    Test {
        /// Exact names or IDs from tp portal list --verbose.
        #[arg(conflicts_with = "ids", value_name = "PORTAL", add = Live::Portal)]
        portals: Vec<String>,
        /// Use only portal IDs.
        #[arg(long = "id", value_name = "ID", num_args = 1.., add = Live::PortalId)]
        ids: Vec<String>,
    },
    /// Delete one standalone portal by ID.
    Delete {
        /// Standalone portal ID from tp portal list --verbose.
        #[arg(add = Live::StandaloneId)]
        id: String,
    },
}

#[derive(clap::Args, Debug, Default)]
pub struct PortalFilters {
    /// Match a source name exactly, ignoring case.
    #[arg(long, add = Live::Source)]
    source: Option<String>,
    /// Match a protocol such as vless or trojan.
    #[arg(long, add = Live::Protocol)]
    protocol: Option<String>,
    /// Sort by name or fastest cached latency first.
    #[arg(long, value_enum)]
    sort: Option<PortalSort>,
    /// Maximum number of matching portals.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    limit: Option<u32>,
}

#[derive(clap::ValueEnum, Debug, Clone, Copy)]
enum PortalSort {
    Name,
    Latency,
}

#[derive(clap::Args, Debug)]
pub struct SubscriptionTarget {
    /// Exact name or ID from tp subscription list -v.
    #[arg(required_unless_present = "id", conflicts_with = "id", add = Live::Subscription)]
    subscription: Option<String>,
    /// Select by ID only.
    #[arg(long, add = Live::SubscriptionId)]
    id: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum SubscriptionCommand {
    /// List subscriptions and portal counts. Use -v for IDs.
    List {
        /// Include full URLs in JSON. These may contain credentials.
        #[arg(long)]
        include_urls: bool,
    },
    /// Show a subscription, including usage and expiration when supplied.
    Show(SubscriptionTarget),
    /// Fetch and save a subscription.
    #[command(after_help = "Example:\n  tp subscription add - < subscription-url.txt")]
    Add {
        /// HTTP or HTTPS URL. Use - for stdin to keep secrets out of shell history.
        url: String,
    },
    /// Fetch a subscription again and replace its cached portals.
    #[command(
        after_help = "Examples:\n  tp subscription refresh Personal\n  tp subscription refresh --id <id>"
    )]
    Refresh(SubscriptionTarget),
    /// Delete one remote subscription and its cached portals.
    Delete(SubscriptionTarget),
}

#[derive(Subcommand, Debug)]
pub enum SettingsCommand {
    /// Show the saved portal, listener and log level.
    Get,
    /// Save settings for the next connection.
    #[command(
        after_help = "Examples:\n  tp settings set --portal \"New York\"\n  tp settings set --log-level info"
    )]
    Set {
        /// Save an exact portal name or ID for tp connect. Leaves the current tunnel alone.
        #[arg(long, conflicts_with = "selected_node", add = Live::Portal)]
        portal: Option<String>,
        /// Save a portal by ID only, from tp portal list --verbose.
        #[arg(long, value_name = "ID", add = Live::PortalId)]
        selected_node: Option<String>,
        /// Base address for local listeners, e.g. 127.0.0.1:1080.
        #[arg(long, value_name = "IP:PORT")]
        socks_listen: Option<String>,
        /// Xray logging level (error, warn, info or debug).
        #[arg(long, value_name = "LEVEL", add = completion::log_levels())]
        log_level: Option<String>,
    },
}

/// Quiet status is a predicate. All other commands report whether the request succeeded.
pub async fn run(cli: Cli) -> i32 {
    if matches!(cli.command, CliCommand::Status { quiet: true }) {
        let timeout = Duration::from_millis(cli.timeout_ms);
        return match tokio::time::timeout(timeout, execute(cli)).await {
            Ok(Ok(code)) => code,
            _ => 2,
        };
    }
    #[cfg(not(target_os = "macos"))]
    if cli.socket.is_none() && !matches!(cli.command, CliCommand::Completion(_)) {
        eprintln!("--socket <path> is required (see --help)");
        return 2;
    }
    let json = cli.json;
    let verbose = cli.verbose;
    match execute(cli).await {
        Ok(code) => code,
        Err(mut error) => {
            strip_input(error.detail.as_mut());
            report_error(&error, json, verbose);
            match error.code {
                ErrorCode::Unsupported => 2,
                _ => 1,
            }
        }
    }
}

// Parser diagnostics can include the submitted link or the beginning of a provider response.
fn strip_input(detail: Option<&mut serde_json::Value>) {
    if let Some(serde_json::Value::Object(fields)) = detail {
        fields.remove("raw");
        fields.remove("head");
    }
}

fn report_error(error: &ErrorBody, json: bool, verbose: bool) {
    if json {
        match serde_json::to_string_pretty(error) {
            Ok(text) => eprintln!("{text}"),
            Err(err) => eprintln!(
                "{{\"code\":\"internal\",\"message\":\"failed to serialize error: {err}\"}}"
            ),
        }
    } else {
        let message = error
            .message
            .lines()
            .map(output::clean)
            .collect::<Vec<_>>()
            .join("\n");
        eprintln!("Error: {message}");
        if verbose {
            eprintln!("  Code    {}", error.code);
            if let Some(detail) = &error.detail {
                eprintln!("  Detail  {}", output::clean(&detail.to_string()));
            }
        }
    }
}

async fn execute(cli: Cli) -> Result<i32, ErrorBody> {
    // Each command finishes local input before opening its one daemon connection.
    let topics: &[Topic] = match cli.command {
        CliCommand::Connect { .. } | CliCommand::Switch { .. } | CliCommand::Disconnect => {
            &[Topic::State, Topic::Notice]
        }
        CliCommand::Portal(PortalCommand::Test { .. }) => &[Topic::Probe],
        CliCommand::Daemon(DaemonCommand::Events) => &ALL_TOPICS,
        _ => &[],
    };
    let open = |required| connect(cli.socket.as_deref(), required, topics);
    let client;
    match cli.command {
        CliCommand::Completion(command) => return completion::run(command).await,
        CliCommand::Doctor => return doctor::run(&cli).await,
        CliCommand::Subscription(SubscriptionCommand::Show(target)) => {
            client = open(Some(Capability::Subscriptions)).await?;
            let subscriptions = portals::subscriptions(&client).await?;
            let sub = subscriptions::select(&subscriptions, &target)?;
            if cli.json {
                print_json(&subscriptions::json(sub, false)?)?;
            } else {
                print!(
                    "{}",
                    output::subscription_details(sub, timestamp_ms(SystemTime::now()))
                );
            }
        }
        CliCommand::Subscription(SubscriptionCommand::List { include_urls }) => {
            if include_urls && !cli.json {
                return Err(bad_request(
                    "--include-urls requires --json. Full URLs may contain credentials.",
                ));
            }
            client = open(Some(Capability::Subscriptions)).await?;
            let subscriptions = portals::subscriptions(&client).await?;
            if cli.json {
                let items = subscriptions
                    .iter()
                    .map(|sub| subscriptions::json(sub, include_urls))
                    .collect::<Result<Vec<_>, _>>()?;
                print_json(&items)?;
            } else {
                print!(
                    "{}",
                    output::subscription_list(
                        &subscriptions,
                        cli.verbose,
                        timestamp_ms(SystemTime::now()),
                        output::columns()
                    )
                );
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
                subscription_confirmation(&client, "Added", id, cli.verbose).await;
            }
        }
        CliCommand::Subscription(SubscriptionCommand::Refresh(target)) => {
            client = open(Some(Capability::SubscriptionFetch)).await?;
            let id = subscriptions::resolve(&client, target).await?;
            expect_ok(
                client
                    .request(Request::RefreshSubscription { id: id.clone() })
                    .await?,
            )?;
            if cli.json {
                print_json(&Response::Ok)?;
            } else {
                subscription_confirmation(&client, "Refreshed", &id, cli.verbose).await;
            }
        }
        CliCommand::Portal(PortalCommand::Delete { id }) => {
            client = open(Some(Capability::PortalDeletion)).await?;
            let node_id = NodeId::new(id);
            expect_ok(
                client
                    .request(Request::DeleteNode {
                        node_id: node_id.clone(),
                    })
                    .await?,
            )?;
            if cli.json {
                print_json(&Response::Ok)?;
            } else {
                println!("Deleted portal {}", output::clean(node_id.as_str()));
            }
        }
        CliCommand::Subscription(SubscriptionCommand::Delete(target)) => {
            client = open(Some(Capability::PortalDeletion)).await?;
            let label = target.subscription.clone();
            let id = subscriptions::resolve(&client, target).await?;
            expect_ok(
                client
                    .request(Request::DeleteSubscription { id: id.clone() })
                    .await?,
            )?;
            if cli.json {
                print_json(&Response::Ok)?;
            } else {
                println!(
                    "Deleted subscription {} and its cached portals",
                    output::clean(label.as_deref().unwrap_or(id.as_str()))
                );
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
                match ids.len() {
                    0 => println!("No new portals added"),
                    1 => println!("Added 1 portal"),
                    n => println!("Added {n} portals"),
                }
                if cli.verbose {
                    for id in ids {
                        println!("  {}", output::clean(id.as_str()));
                    }
                }
            }
        }
        CliCommand::Daemon(DaemonCommand::Info) => {
            client = open(None).await?;
            let hello = client.hello();
            if cli.json {
                print_json(hello)?;
            } else {
                let uptime = timestamp_ms(SystemTime::now()).saturating_sub(hello.started_at_ms);
                println!(
                    "Teleport daemon {} · up for {}",
                    output::clean(&hello.daemon_version),
                    output::duration(uptime)
                );
                if cli.verbose {
                    println!("IPC version      {}", hello.protocol_version);
                    println!("Process ID       {}", hello.pid);
                    let capabilities: Vec<_> = hello
                        .capabilities
                        .iter()
                        .copied()
                        .map(capability_str)
                        .collect();
                    println!("Capabilities     {}", capabilities.join(", "));
                }
            }
        }
        CliCommand::Status { quiet } => {
            client = open(None).await?;
            let view = status(&client).await?;
            if quiet {
                client.close().await;
                return Ok(i32::from(view.stage != Stage::Connected));
            }
            let portal = tokio::time::timeout(
                LABEL_TIMEOUT,
                portals::status_portal(&client, &view, cli.verbose || cli.json),
            )
            .await
            .unwrap_or_default();
            if cli.json {
                print_json(&portals::status_json(
                    &view,
                    portal.as_ref(),
                    timestamp_ms(SystemTime::now()),
                ))?;
            } else {
                print!(
                    "{}",
                    output::status(
                        &view,
                        portal.as_ref(),
                        cli.verbose,
                        output::color_enabled(),
                        timestamp_ms(SystemTime::now())
                    )
                );
            }
        }
        CliCommand::Portal(PortalCommand::List(filters)) => {
            client = open(None).await?;
            portals::display(&client, None, &filters, cli.json, cli.verbose).await?;
        }
        CliCommand::Portal(PortalCommand::Search { query, filters }) => {
            client = open(None).await?;
            portals::display(&client, Some(&query), &filters, cli.json, cli.verbose).await?;
        }
        CliCommand::Portal(PortalCommand::Show { portal, id }) => {
            client = open(None).await?;
            let mut nodes = portals::list(&client).await?;
            let id = match id {
                Some(id) => NodeId::new(id),
                None => portals::resolve(&nodes, portal.as_deref().unwrap_or_default(), "--id")?,
            };
            nodes.retain(|node| node.id == id);
            let item = portals::overview(&client, nodes)
                .await
                .into_iter()
                .next()
                .ok_or_else(|| {
                    tp_contract::error::not_found(
                        "Portal not found. Run `tp portal list -v` to see IDs.",
                    )
                })?;
            if cli.json {
                print_json(&item)?;
            } else {
                print!(
                    "{}",
                    output::portal_details(&item, timestamp_ms(SystemTime::now()))
                );
            }
        }
        CliCommand::Connect { ref portal, ref id } | CliCommand::Switch { ref portal, ref id } => {
            client = open(Some(Capability::TunMode)).await?;
            let mut nodes = Vec::new();
            let node_id = if let Some(portal) = portal {
                nodes = portals::list(&client).await?;
                portals::resolve(&nodes, portal, "--id")?
            } else if let Some(id) = id {
                NodeId::new(id)
            } else {
                portals::settings(&client)
                    .await?
                    .selected_node
                    .ok_or_else(|| {
                        conflict(
                            "No portal selected. Run `tp portal list`, then `tp connect <portal>`.",
                        )
                    })?
            };
            let request = if matches!(cli.command, CliCommand::Connect { .. }) {
                Request::Connect {
                    node_id,
                    mode: CONNECT_MODE,
                }
            } else {
                Request::SwitchNode { node_id }
            };
            let view = change_connection(&client, request, cli.timeout_ms).await?;
            print_view(&client, &view, nodes, cli.json, cli.verbose).await?;
        }
        CliCommand::Disconnect => {
            client = open(None).await?;
            // Read the current state first to avoid issuing a disconnect when already disconnected.
            let current = status(&client).await?;
            if current.stage == Stage::Disconnected {
                if cli.json {
                    print_json(&current)?;
                } else {
                    println!("Already disconnected");
                }
            } else {
                let view = change_connection(&client, Request::Disconnect, cli.timeout_ms).await?;
                print_view(&client, &view, Vec::new(), cli.json, cli.verbose).await?;
            }
        }
        CliCommand::Portal(PortalCommand::Test { portals, ids }) => {
            if portals.is_empty() && ids.is_empty() {
                return Err(bad_request(
                    "Specify at least one portal. Run `tp portal list` to see available portals.",
                ));
            }
            client = open(Some(Capability::Probe)).await?;
            let mut nodes = if portals.is_empty() {
                Vec::new()
            } else {
                portals::list(&client).await?
            };
            let mut node_ids: Vec<NodeId> = ids.into_iter().map(NodeId::new).collect();
            for portal in portals {
                node_ids.push(portals::resolve(&nodes, &portal, "--id")?);
            }
            let mut seen = std::collections::HashSet::new();
            node_ids.retain(|id| seen.insert(id.clone()));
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
                if nodes.is_empty() {
                    nodes = portals::labels_after_action(&client).await;
                }
                print!(
                    "{}",
                    output::probe_results(&nodes, &results, cli.verbose, output::columns())
                );
            }
        }
        CliCommand::Daemon(DaemonCommand::Events) => {
            client = open(None).await?;
            let mut events = client.events();
            loop {
                tokio::select! {
                    received = events.recv() => match received {
                        Ok(event) => print_event(&event, cli.json, cli.verbose)?,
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
                        break;
                    }
                }
            }
        }
        CliCommand::Daemon(DaemonCommand::Logs { lines }) => {
            client = open(None).await?;
            let logs = match client.request(Request::TailLogs { lines }).await? {
                Response::Logs { logs } => logs,
                _ => return Err(unexpected("daemon logs")),
            };
            if cli.json {
                print_json(&logs)?;
            } else {
                let now = timestamp_ms(SystemTime::now());
                for line in logs {
                    println!("{}", output::log_line(&line, cli.verbose, now));
                }
            }
        }
        CliCommand::Settings(SettingsCommand::Get) => {
            client = open(None).await?;
            let settings = portals::settings(&client).await?;
            if cli.json {
                print_json(&settings)?;
            } else {
                if let Some(id) = &settings.selected_node {
                    let nodes = portals::list(&client).await.unwrap_or_default();
                    println!("Next connection  {}", output::label(&nodes, id));
                    if cli.verbose {
                        println!("Portal ID        {}", output::clean(id.as_str()));
                    }
                } else {
                    println!("Next connection  None");
                }
                println!("Listener base    {}", output::clean(&settings.socks_listen));
                println!("Log level        {}", settings.log_level.as_str());
            }
        }
        CliCommand::Settings(SettingsCommand::Set {
            socks_listen,
            portal,
            selected_node,
            log_level,
        }) => {
            if socks_listen.is_none()
                && portal.is_none()
                && selected_node.is_none()
                && log_level.is_none()
            {
                return Err(bad_request(
                    "Choose a setting to change. Run `tp settings set --help` for options.",
                ));
            }
            let log_level = log_level.as_deref().map(parse_log_level).transpose()?;
            client = open(None).await?;
            let selected_node = match portal {
                Some(name) => Some(portals::resolve(
                    &portals::list(&client).await?,
                    &name,
                    "--selected-node",
                )?),
                None => selected_node.map(NodeId::new),
            };
            let patch = SettingsPatch {
                socks_listen,
                selected_node,
                log_level,
            };
            expect_ok(client.request(Request::PatchSettings { patch }).await?)?;
            if cli.json {
                print_json(&Response::Ok)?;
            } else {
                println!("Settings saved for the next connection");
            }
        }
    }
    client.close().await;
    Ok(0)
}

async fn subscription_confirmation(
    client: &Client,
    action: &str,
    id: &SubscriptionId,
    verbose: bool,
) {
    let lookup = async {
        if !client
            .hello()
            .capabilities
            .contains(&Capability::Subscriptions)
        {
            return None;
        }
        // A legacy catalog can have multiple rows for one ID. Only the daemon knows which changed.
        let mut matches = portals::subscriptions(client)
            .await
            .ok()?
            .into_iter()
            .filter(|sub| sub.id == *id);
        let sub = matches.next()?;
        matches.next().is_none().then_some(sub)
    };
    if let Ok(Some(sub)) = tokio::time::timeout(LABEL_TIMEOUT, lookup).await {
        let unit = if sub.node_count == 1 {
            "portal"
        } else {
            "portals"
        };
        println!(
            "{action} {} · {} {unit}",
            output::subscription_name(&sub),
            sub.node_count
        );
        if verbose {
            println!("  ID  {}", output::clean(id.as_str()));
        }
    } else {
        println!("{action} subscription {}", output::clean(id.as_str()));
    }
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

async fn print_view(
    client: &Client,
    view: &ConnectionView,
    mut nodes: Vec<NodeView>,
    json: bool,
    verbose: bool,
) -> Result<(), ErrorBody> {
    if json {
        return print_json(view);
    }
    // A catalog too large for IPC closes the socket. Optional labels must wait until the action finishes.
    if nodes.is_empty() && view.node_id.is_some() {
        nodes = portals::labels_after_action(client).await;
    }
    print!("{}", output::confirmation(view, &nodes, verbose));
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

fn print_event(event: &Event, json: bool, verbose: bool) -> Result<(), ErrorBody> {
    if json {
        let line = serde_json::to_string(event).map_err(|e| internal(e.to_string()))?;
        println!("{line}");
        return Ok(());
    }
    match event {
        Event::State { view } => {
            print!("state: {}", view.stage.as_str());
            if let Some(phase) = view.phase {
                print!(" ({})", phase.as_str());
            }
            if let Some(node) = &view.node_id {
                print!(" portal={}", output::clean(node.as_str()));
            }
            println!();
        }
        Event::Log { line } => println!(
            "log  {}",
            output::log_line(line, verbose, timestamp_ms(SystemTime::now()))
        ),
        Event::Probe { result } => {
            let id = output::clean(result.node_id.as_str());
            if let Some(error) = &result.error {
                println!(
                    "probe  {id} · Failed [{}] {}",
                    error.code,
                    output::clean(&error.message)
                );
            } else {
                println!("probe  {id} · {}", output::latency(Some(result)));
            }
        }
        Event::Notice { notice } => println!(
            "notice [{:?}] [{}] {}",
            notice.severity,
            notice.code,
            output::clean(&notice.message)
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
        parse(&["tp", "daemon", "info"]);
        parse(&["tp", "daemon", "events"]);
        assert!(matches!(
            parse(&["tp", "daemon", "logs"]).command,
            CliCommand::Daemon(DaemonCommand::Logs { lines: 50 })
        ));
        parse(&["tp", "daemon", "logs", "50"]);
        assert!(parse(&["tp", "portal", "list", "-v"]).verbose);
        assert!(Cli::try_parse_from([
            "tp",
            "settings",
            "set",
            "--portal",
            "Berlin",
            "--selected-node",
            "abc"
        ])
        .is_err());
        for args in [
            ["tp", "--json", "subscription", "list", "--include-urls"],
            ["tp", "subscription", "list", "--include-urls", "--json"],
        ] {
            let cli = parse(&args);
            assert!(
                cli.json
                    && matches!(
                        cli.command,
                        CliCommand::Subscription(SubscriptionCommand::List { include_urls: true })
                    )
            );
        }
        parse(&["tp", "status"]);
        parse(&["tp", "doctor", "--json"]);
        parse(&["tp", "portal", "show", "Berlin"]);
        parse(&[
            "tp",
            "portal",
            "search",
            "🇩🇪",
            "--protocol",
            "VLESS",
            "--sort",
            "latency",
            "--limit",
            "3",
        ]);
        assert!(Cli::try_parse_from(["tp", "portal", "list", "--limit", "0"]).is_err());
        for command in ["show", "refresh", "delete"] {
            parse(&["tp", "subscription", command, "Personal"]);
            parse(&["tp", "subscription", command, "--id", "sub-1"]);
            assert!(Cli::try_parse_from([
                "tp",
                "subscription",
                command,
                "Personal",
                "--id",
                "sub-1"
            ])
            .is_err());
        }
        parse(&["tp", "connect", "node-1"]);
        parse(&["tp", "disconnect"]);
        parse(&["tp", "switch", "node-2"]);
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
    fn diagnostics_require_the_daemon_group() {
        for args in [
            &["tp", "info"][..],
            &["tp", "events"],
            &["tp", "logs", "50"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
        let cli = parse(&["tp", "daemon", "--json", "logs", "50"]);
        assert!(cli.json);
        assert!(matches!(
            cli.command,
            CliCommand::Daemon(DaemonCommand::Logs { lines: 50 })
        ));
    }

    #[test]
    fn global_options_work_across_command_groups() {
        for args in [
            ["tp", "portal", "list", "--json", "--verbose"],
            ["tp", "--json", "portal", "list", "--verbose"],
            ["tp", "--verbose", "portal", "list", "--json"],
        ] {
            let cli = parse(&args);
            assert!(cli.json && cli.verbose);
        }
        let cli = parse(&["tp", "--socket", "/tmp/x.sock", "portal", "--json", "list"]);
        assert_eq!(cli.socket.as_deref(), Some(Path::new("/tmp/x.sock")));
        assert!(cli.json);
        assert_eq!(cli.timeout_ms, DEFAULT_TIMEOUT_MS);
        assert!(matches!(
            cli.command,
            CliCommand::Portal(PortalCommand::List(_))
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
            diagnostics: None,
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

    fn portal(id: &str, name: &str) -> NodeView {
        NodeView {
            id: NodeId::new(id),
            name: name.into(),
            protocol: "vless".into(),
            endpoint: format!("{id}.example.invalid:443"),
            source: Some(tp_contract::model::NodeSource::Manual),
            shareable: false,
            probe: None,
        }
    }

    #[test]
    fn exact_names_and_ids_never_guess_between_matches() {
        let nodes = [
            portal("a", "Berlin"),
            portal("b", "Berlin"),
            portal("c", "a"),
            portal("d", "New York"),
        ];
        assert_eq!(
            portals::resolve(&nodes, "New York", "--id").unwrap(),
            nodes[3].id
        );
        assert_eq!(portals::resolve(&nodes, "b", "--id").unwrap(), nodes[1].id);
        for query in ["berlin", "New", "New York "] {
            assert_eq!(
                portals::resolve(&nodes, query, "--id").unwrap_err().code,
                ErrorCode::NotFound
            );
        }
        let ambiguous = portals::resolve(&nodes, "Berlin", "--id").unwrap_err();
        assert!(ambiguous.message.contains("--id"));
        assert!(ambiguous.message.contains("a.example.invalid"));
        assert!(ambiguous.message.contains("b.example.invalid"));
        assert_eq!(
            portals::resolve(&nodes, "a", "--id").unwrap_err().code,
            ErrorCode::Conflict
        );
        assert!(Cli::try_parse_from(["tp", "switch"]).is_err());
        assert!(Cli::try_parse_from(["tp", "connect", "Berlin", "--id", "a"]).is_err());
        assert!(Cli::try_parse_from(["tp", "portal", "test", "--id", "a", "b"]).is_ok());
    }

    #[test]
    fn copied_names_cannot_silently_select_a_different_portal() {
        let nodes = [portal("a", "West\n1"), portal("b", "West�1")];
        for list in [&nodes[..1], &nodes[..]] {
            let error = portals::resolve(list, "West�1", "--id").unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            assert!(error.message.contains("--id"));
        }
        for node in &nodes {
            assert!(output::label(&nodes, &node.id).contains(&node.endpoint));
        }
    }

    #[test]
    fn search_combines_filters_before_sorting_and_limiting_cached_results() {
        let sub: tp_contract::model::SubscriptionView = serde_json::from_value(serde_json::json!({
            "id": "sub", "url": "https://example.invalid/private", "node_count": 4,
            "profile_title": "Personal"
        }))
        .unwrap();
        let mut nodes = vec![
            portal("a", "🇩🇪 Берлин"),
            portal("b", "Берлин 2"),
            portal("c", "Paris"),
            portal("d", "Берлин 3"),
            portal("e", "Берлин 4"),
        ];
        for n in &mut nodes[..4] {
            n.source = Some(tp_contract::model::NodeSource::Subscription { id: sub.id.clone() });
        }
        nodes[3].protocol = "trojan".into();
        let samples = [("a", 55), ("b", 22), ("c", 1), ("d", 2), ("e", 3)]
            .map(|(id, ms)| {
                (
                    NodeId::new(id),
                    ProbeResult::measured(NodeId::new(id), ms, 1),
                )
            })
            .into();
        let mut rows = portals::rows(nodes, &[sub], &samples, None);
        portals::filter(&mut rows, Some("SONAL"), &PortalFilters::default());
        assert_eq!(rows.len(), 4);
        rows[0].latency_ms = None;
        let filters = PortalFilters {
            source: Some("personal".into()),
            protocol: Some("VLESS".into()),
            sort: Some(PortalSort::Latency),
            limit: Some(1),
        };
        portals::filter(&mut rows, Some("бЕР"), &filters);
        assert_eq!(rows.len(), 1);
        let row = serde_json::to_value(&rows[0]).unwrap();
        assert_eq!(row["name"], "Берлин 2");
        assert_eq!(row["source_name"], "Personal");
        assert_eq!(row["latency_ms"], 22);
        assert!(row["connected"].is_null());
        assert!(!row.to_string().contains("private"));
        portals::filter(&mut rows, Some("absent"), &filters);
        assert!(rows.is_empty());
    }

    #[test]
    fn status_separates_saved_portals_from_sessions_and_recovery() {
        use tp_contract::model::{ConnectPhase, StatsView};
        let mut node = portal("abc", "Berlin");
        node.probe = Some(ProbeResult::measured(node.id.clone(), 42, 1));
        let p = portals::StatusPortal {
            node,
            label: "Berlin".into(),
            source: "Personal".into(),
        };
        let render = |view: &ConnectionView, verbose| {
            output::status(view, Some(&p), verbose, false, 4_980_001)
        };
        let mut view = ConnectionView::default();
        assert_eq!(
            render(&view, false),
            "○ Disconnected\n  Next connection: Berlin · Personal\n"
        );
        let json = portals::status_json(&view, Some(&p), 0);
        assert_eq!(json["next_portal"]["name"], "Berlin");
        assert!(json.get("portal").is_none());
        assert!(output::status(&view, None, false, false, 0).contains("tp portal list"));
        view.last_error = Some(conflict("Tunnel failed\nagain"));
        let failed = render(&view, false);
        assert!(failed.contains("Tunnel failed�again"));
        assert!(failed.contains("tp daemon logs 20") && !failed.contains("conflict"));
        assert!(render(&view, true).contains("conflict"));

        let mut view = ConnectionView {
            stage: Stage::Connected,
            mode: Some(RunMode::Tun),
            node_id: Some(p.node.id.clone()),
            connected_since_ms: Some(1),
            ..Default::default()
        };
        let text = render(&view, false);
        assert_eq!(
            text,
            "● Connected to Berlin for 1h 23m\n  VLESS · Personal\n"
        );
        assert!(output::status(&view, None, false, false, 0).contains("Portal ID  abc"));
        assert!(output::status(&view, None, false, true, 0).starts_with("\x1b[32m●\x1b[0m"));
        view.datapath.pid = Some(42);
        view.datapath.version = Some("Xray 1.0\nextra".into());
        view.stats = Some(StatsView {
            uplink_bytes: 0,
            downlink_bytes: 1_240_000_000,
            sampled_at_ms: 2,
        });
        assert_eq!(render(&view, false), text);
        let json = portals::status_json(&view, Some(&p), 4_980_001);
        assert_eq!(json["stage"], "connected");
        assert_eq!(json["node_id"], "abc");
        assert_eq!(json["portal"]["source"], "Personal");
        assert_eq!(json["duration_seconds"], 4980);
        assert_eq!(json["latency_ms"], 42);
        assert_eq!(json["latency_tested_at_ms"], 1);
        let details = render(&view, true);
        for value in [
            "TUN",
            "abc.example.invalid:443",
            "Portal ID  abc",
            "Xray 1.0",
            "Xray PID   42",
            "42 ms (cached)",
            "1.24 GB",
            "0 B",
        ] {
            assert!(details.contains(value), "{details}");
        }
        assert!(!details.contains("extra"));
        view.phase = Some(ConnectPhase::CommittingRoutes);
        for (stage, message) in [
            (Stage::Connecting, "Configuring network routes"),
            (Stage::Reconnecting, "Traffic may bypass"),
            (Stage::WaitingForNetwork, "reconnect automatically"),
            (Stage::Disconnecting, "Disconnecting"),
        ] {
            view.stage = stage;
            let json = portals::status_json(&view, Some(&p), 0);
            assert_eq!(json["target_portal"]["id"], "abc");
            assert!(json.get("portal").is_none() && json.get("duration_seconds").is_none());
            let text = render(&view, false);
            assert!(text.starts_with("◌ ") && text.contains(message));
            assert!(text.contains("Berlin"));
            assert!(
                !text.contains("1h 23m") && !text.contains("Download") && !text.contains("Latency")
            );
        }
    }

    #[tokio::test]
    async fn quiet_status_only_reads_the_stage_and_distinguishes_unavailable() {
        let dir = std::env::temp_dir().join(format!("tp-cli-quiet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
        for (stage, expected) in [
            (Stage::Connected, 0),
            (Stage::Connecting, 1),
            (Stage::Disconnecting, 1),
            (Stage::Disconnected, 1),
            (Stage::Reconnecting, 1),
            (Stage::WaitingForNetwork, 1),
        ] {
            let daemon = async {
                let mut conn = handshake(&server, vec![Capability::ProbeCache]).await;
                reply(
                    &mut conn,
                    Request::Status,
                    Response::Status(ConnectionView {
                        stage,
                        node_id: Some(NodeId::new("abc")),
                        ..Default::default()
                    }),
                )
                .await;
                assert!(conn.next_frame().await.is_err());
            };
            let mut cli = parse(&["tp", "--json", "status", "-q", "--verbose"]);
            cli.socket = Some(server.path().to_owned());
            let (code, ()) = tokio::join!(run(cli), daemon);
            assert_eq!(code, expected);
        }
        let mut cli = parse(&["tp", "status", "--quiet"]);
        cli.socket = Some(dir.join("missing.sock"));
        assert_eq!(run(cli).await, 2);
        let mut cli = parse(&["tp", "status", "--quiet", "--timeout-ms", "20"]);
        cli.socket = Some(server.path().to_owned());
        assert_eq!(run(cli).await, 2);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn table_handles_unicode_and_keeps_source_urls_out_of_text() {
        use tp_contract::model::{NodeSource, SubscriptionView};
        use unicode_width::UnicodeWidthStr;
        // An older daemon can still send the obsolete error field.
        let sub: SubscriptionView = serde_json::from_value(serde_json::json!({
            "id": "remote", "url": "https://user:secret@example.invalid/feed?token=secret",
            "node_count": 1, "last_error": {"code": "io", "message": "stale failure"}
        }))
        .unwrap();
        let subscriptions = std::slice::from_ref(&sub);
        let safe = subscriptions::json(&sub, false).unwrap();
        assert_eq!(safe["id"], "remote");
        for include_urls in [false, true] {
            let item = &subscriptions::json(&sub, include_urls).unwrap();
            assert!(item.get("last_error").is_none());
        }
        assert!(safe.get("url").is_none() && !safe.to_string().contains("secret"));
        assert_eq!(subscriptions::json(&sub, true).unwrap()["url"], sub.url);
        let list = output::subscription_list(subscriptions, false, 0, 80);
        assert!(list.contains("example.invalid") && !list.contains("secret"));
        assert!(!list.contains("stale failure"));
        let mut nodes = [
            portal("a", "東京"),
            portal("b", "Paris\n\x1b"),
            portal("c", "Berlin"),
        ];
        nodes[0].source = Some(NodeSource::Subscription { id: sub.id.clone() });
        let samples = [
            (
                nodes[0].id.clone(),
                ProbeResult::measured(nodes[0].id.clone(), 42, 1),
            ),
            (
                nodes[1].id.clone(),
                ProbeResult::failed(nodes[1].id.clone(), internal("failed"), 1),
            ),
        ]
        .into();
        let view = ConnectionView {
            stage: Stage::Connected,
            node_id: Some(nodes[0].id.clone()),
            ..Default::default()
        };
        let rows = portals::rows(nodes.into(), &[sub], &samples, Some(&view));
        let text = output::portal_list(&rows, false, 80);
        assert!(text.contains("● 東京") && text.contains("example.invalid"));
        assert!(!text.contains("secret") && !text.contains('\x1b'));
        assert!(text.contains("42 ms") && text.contains("Failed") && text.contains("—"));
        let positions: Vec<_> = text
            .lines()
            .skip(1)
            .map(|row| row.split_once("VLESS").unwrap().0.width())
            .collect();
        assert_eq!(positions.len(), 3);
        assert!(positions.iter().all(|n| *n == positions[0]));
    }

    async fn reply(conn: &mut tp_ipc::Connection, expected: Request, response: Response) {
        use tp_contract::protocol::{Frame, Outcome};
        let Frame::Request { id, request } = conn.next_frame().await.unwrap() else {
            panic!("expected request")
        };
        assert_eq!(request, expected);
        conn.send(Frame::response(id, Outcome::ok(response)))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn tab_reads_only_the_requested_catalog_and_never_uses_saved_links() {
        use tp_contract::model::{NodeSource, SubscriptionView};
        let dir = std::env::temp_dir().join(format!("tp-tab-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("s")).await.unwrap();
        let sub: SubscriptionView = serde_json::from_value(serde_json::json!({
            "id": "sub-1", "profile_title": "My Network", "node_count": 1,
            "url": "https://example.invalid/private"
        }))
        .unwrap();
        let mut local = sub.clone();
        local.id = SubscriptionId::new("local");
        let mut subscribed = portal("b", "🇯🇵 東京");
        subscribed.source = Some(NodeSource::Subscription { id: sub.id.clone() });
        let manual = portal("a", "New York");
        let nodes = vec![
            manual.clone(),
            subscribed,
            portal("c", "New York"),
            portal("d", "Bad\nname"),
            portal("e", "--help"),
            portal("f", "https://example.invalid/secret"),
        ];
        let query = |args: &[&str]| {
            let mut words = vec![
                "tp".into(),
                format!("--socket={}", server.path().display()).into(),
            ];
            words.extend(args.iter().map(std::ffi::OsString::from));
            tokio::task::spawn_blocking(move || completion::candidates(words).unwrap())
        };
        let subscriptions = || {
            (
                Request::ListSubscriptions,
                Response::Subscriptions {
                    subscriptions: vec![sub.clone(), local.clone()],
                },
            )
        };
        let portals = || {
            (
                Request::ListNodes { source: None },
                Response::Nodes {
                    nodes: nodes.clone(),
                },
            )
        };
        let cases: &[(&[&str], _, &[&str])] = &[
            (&["connect", ""], vec![portals()], &["New York", "🇯🇵 東京"]),
            (&["switch", "🇯🇵"], vec![portals()], &["🇯🇵 東京"]),
            (&["portal", "show", "New "], vec![portals()], &["New York"]),
            (
                &["portal", "test", "--id", "a", "b"],
                vec![portals()],
                &["b"],
            ),
            (
                &["portal", "delete", ""],
                vec![(
                    Request::ListNodes {
                        source: Some(NodeSource::Manual),
                    },
                    Response::Nodes {
                        nodes: vec![manual],
                    },
                )],
                &["a"],
            ),
            (
                &["portal", "list", "--protocol", ""],
                vec![portals()],
                &["vless"],
            ),
            (
                &["portal", "search", "old", "--source", ""],
                vec![portals(), subscriptions()],
                &["Standalone", "My Network"],
            ),
            (
                &["settings", "set", "--portal", "N"],
                vec![portals()],
                &["New York"],
            ),
            (
                &["settings", "set", "--selected-node", "a"],
                vec![portals()],
                &["a"],
            ),
            (
                &["subscription", "show", ""],
                vec![subscriptions()],
                &["My Network", "Local file"],
            ),
            (
                &["subscription", "delete", "--id", ""],
                vec![subscriptions()],
                &["sub-1"],
            ),
            (
                &["subscription", "refresh", ""],
                vec![subscriptions()],
                &["My Network"],
            ),
        ];
        for (args, requests, expected) in cases {
            let daemon = async {
                let mut conn = handshake(&server, vec![Capability::Subscriptions]).await;
                for (request, response) in requests {
                    reply(&mut conn, request.clone(), response.clone()).await;
                }
                assert!(conn.next_frame().await.is_err());
            };
            let (values, ()) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(query(args), daemon)
            })
            .await
            .expect("completion stalled");
            assert_eq!(values.unwrap(), *expected, "{args:?}");
        }
        // A listening daemon which never answers hello must not freeze the shell.
        let pending = query(&["connect", "N"]);
        let _silent = server.accept().await.unwrap();
        assert!(tokio::time::timeout(Duration::from_secs(2), pending)
            .await
            .unwrap()
            .unwrap()
            .is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn doctor_requests_only_diagnostics_and_status_and_reports_component_failures() {
        use tp_contract::model::{DaemonDiagnostics, DaemonHello};
        let dir = std::env::temp_dir().join(format!("tp-cli-doctor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
        for (xray_available, helper_available, code) in [
            (true, None, 0),
            (true, Some(false), 1),
            (false, Some(true), 1),
        ] {
            let daemon = async {
                let mut conn = server.accept().await.unwrap();
                reply(
                    &mut conn,
                    Request::Hello {
                        client_version: CLIENT_VERSION.into(),
                        protocol_version: tp_contract::PROTOCOL_VERSION,
                        diagnostics: true,
                    },
                    Response::Hello(DaemonHello {
                        daemon_version: "test".into(),
                        protocol_version: tp_contract::PROTOCOL_VERSION,
                        capabilities: vec![],
                        pid: 1,
                        started_at_ms: 1,
                        diagnostics: Some(DaemonDiagnostics {
                            portal_count: 50000,
                            xray_available,
                            helper_available,
                        }),
                    }),
                )
                .await;
                reply(
                    &mut conn,
                    Request::Status,
                    Response::Status(ConnectionView::default()),
                )
                .await;
                assert!(conn.next_frame().await.is_err());
            };
            let cli = parse(&[
                "tp",
                "--socket",
                server.path().to_str().unwrap(),
                "doctor",
                "--json",
            ]);
            let (actual, ()) = tokio::join!(execute(cli), daemon);
            assert_eq!(actual.unwrap(), code);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn listing_uses_only_cached_batches_and_never_marks_a_reconnect_target_active() {
        let dir = std::env::temp_dir().join(format!("tp-cli-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
        let nodes: Vec<_> = (0..257).map(|i| portal(&i.to_string(), "Berlin")).collect();
        let daemon = async {
            let mut conn = handshake(&server, vec![Capability::ProbeCache]).await;
            for batch in nodes.chunks(256) {
                let node_ids = batch.iter().map(|n| n.id.clone()).collect();
                let results = vec![ProbeResult::measured(batch[0].id.clone(), 42, 1)];
                reply(
                    &mut conn,
                    Request::CachedProbes { node_ids },
                    Response::Probes { results },
                )
                .await;
            }
            reply(
                &mut conn,
                Request::Status,
                Response::Status(ConnectionView {
                    stage: Stage::Reconnecting,
                    node_id: Some(nodes[0].id.clone()),
                    ..Default::default()
                }),
            )
            .await;
        };
        let render = async {
            let client = connect(Some(server.path()), None, &[]).await.unwrap();
            let rows = portals::overview(&client, nodes.clone()).await;
            output::portal_list(&rows, true, 120)
        };
        let (text, ()) = tokio::join!(render, daemon);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(text.matches("42 ms").count(), 2);
        assert!(!text.contains('●'));
        assert!(text.contains("256.example.invalid:443"));
    }

    #[tokio::test]
    async fn saving_a_portal_resolves_before_patching_and_never_switches() {
        let dir = std::env::temp_dir().join(format!("tp-cli-selection-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
        for name in ["Berlin", "Tokyo"] {
            let mut cli = parse(&["tp", "settings", "set", "--portal", name, "--json"]);
            cli.socket = Some(server.path().to_owned());
            let daemon = async {
                let mut conn = handshake(&server, vec![]).await;
                reply(
                    &mut conn,
                    Request::ListNodes { source: None },
                    Response::Nodes {
                        nodes: vec![
                            portal("a", "Berlin"),
                            portal("b", "Berlin"),
                            portal("c", "Tokyo"),
                        ],
                    },
                )
                .await;
                if name == "Tokyo" {
                    reply(
                        &mut conn,
                        Request::PatchSettings {
                            patch: SettingsPatch {
                                selected_node: Some(NodeId::new("c")),
                                ..Default::default()
                            },
                        },
                        Response::Ok,
                    )
                    .await;
                }
                assert!(conn.next_frame().await.is_err());
            };
            let (result, ()) = tokio::join!(execute(cli), daemon);
            if name == "Berlin" {
                assert!(result.unwrap_err().message.contains("--selected-node"));
            } else {
                assert_eq!(result.unwrap(), 0);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn confirmations_and_tests_show_the_result_before_diagnostics() {
        let nodes = [portal("a", "Berlin"), portal("b", "Tokyo")];
        let view = ConnectionView {
            stage: Stage::Connected,
            node_id: Some(nodes[0].id.clone()),
            connected_since_ms: Some(0),
            ..Default::default()
        };
        assert_eq!(
            output::confirmation(&view, &nodes, false),
            "Connected to Berlin\n"
        );
        assert!(output::confirmation(&view, &nodes, true).contains("a.example.invalid:443"));
        let probes = [
            ProbeResult::measured(nodes[0].id.clone(), 42, 1),
            ProbeResult::failed(nodes[1].id.clone(), internal("Timed out\nagain"), 1),
        ];
        assert_eq!(
            output::probe_results(&nodes, &probes[..1], false, 80),
            "Berlin · 42 ms\n"
        );
        let text = output::probe_results(&nodes, &probes, true, 80);
        assert!(text.contains("Failed [internal] · Timed out�again"));
        assert_eq!(text.lines().count(), 3);
    }

    #[tokio::test]
    async fn connect_and_switch_resolve_before_sending_an_intent() {
        use tp_contract::model::SettingsView;
        use tp_contract::protocol::Frame;
        let dir = std::env::temp_dir().join(format!("tp-cli-target-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
        let nodes = vec![
            portal("a", "Berlin"),
            portal("b", "Berlin"),
            portal("c", "New York"),
        ];
        let cases: &[(&[&str], Option<&str>)] = &[
            (&["connect"], Some("b")),
            (&["connect"], None),
            (&["switch", "Berlin"], None),
            (&["connect", "New York"], Some("c")),
            (&["switch", "New York"], Some("c")),
            (&["switch", "--id", "a"], Some("a")),
        ];
        for &(args, expected) in cases {
            let mut cli = parse(&[&["tp"][..], args].concat());
            cli.socket = Some(server.path().to_owned());
            let daemon = async {
                let mut conn = handshake(&server, vec![Capability::TunMode]).await;
                subscription(&mut conn).await;
                if args.len() == 1 {
                    let settings = SettingsView {
                        selected_node: expected.map(NodeId::new),
                        ..Default::default()
                    };
                    reply(
                        &mut conn,
                        Request::GetSettings,
                        Response::Settings(settings),
                    )
                    .await;
                } else if args[1] != "--id" {
                    reply(
                        &mut conn,
                        Request::ListNodes { source: None },
                        Response::Nodes {
                            nodes: nodes.clone(),
                        },
                    )
                    .await;
                }
                let Some(id) = expected else {
                    assert!(conn.next_frame().await.is_err());
                    return;
                };
                let node_id = NodeId::new(id);
                let request = if args[0] == "connect" {
                    Request::Connect {
                        node_id,
                        mode: RunMode::Tun,
                    }
                } else {
                    Request::SwitchNode { node_id }
                };
                reply(&mut conn, request, Response::Accepted).await;
                let view = ConnectionView {
                    stage: Stage::Connected,
                    node_id: Some(NodeId::new(id)),
                    mode: Some(RunMode::Tun),
                    ..Default::default()
                };
                conn.send(Frame::event(1, Event::State { view }))
                    .await
                    .unwrap();
                if args.len() == 1 || args[1] == "--id" {
                    // Simulate a daemon closing the socket on a large catalog response.
                    assert!(matches!(
                        conn.next_frame().await.unwrap(),
                        Frame::Request {
                            request: Request::ListNodes { .. },
                            ..
                        }
                    ));
                }
            };
            let (result, ()) = tokio::join!(execute(cli), daemon);
            if expected.is_some() {
                result.unwrap();
            } else {
                assert_eq!(result.unwrap_err().code, ErrorCode::Conflict);
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn probe_subscribes_only_to_results_before_submission() {
        use tp_contract::protocol::{Frame, Outcome};

        let dir = std::env::temp_dir().join(format!("tp-cli-burst-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let server = tp_ipc::Server::bind(&dir.join("test.sock")).await.unwrap();
        let mut cli = parse(&[
            "tp",
            "--json",
            "portal",
            "test",
            "Berlin",
            "target",
            "--timeout-ms",
            "1000",
        ]);
        cli.socket = Some(server.path().to_owned());
        let daemon = async {
            let mut conn = handshake(&server, vec![Capability::Probe]).await;
            assert_eq!(subscription(&mut conn).await, [Topic::Probe]);
            reply(
                &mut conn,
                Request::ListNodes { source: None },
                Response::Nodes {
                    nodes: vec![portal("target", "Berlin")],
                },
            )
            .await;
            let Frame::Request {
                id,
                request: Request::ProbeNodes { node_ids },
            } = conn.next_frame().await.unwrap()
            else {
                panic!("expected probe")
            };
            assert_eq!(node_ids, [NodeId::new("target")]);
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
            let mut cli = parse(&["tp", "--json", action, "--id", "b", "--timeout-ms", "1000"]);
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
            &["subscription", "list", "--include-urls"][..],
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
