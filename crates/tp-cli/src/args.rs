use clap::{Parser, Subcommand};
use std::path::PathBuf;

use crate::completion::{self, CompletionCommand, Live};

const DEFAULT_TIMEOUT_MS: u64 = 30_000;

macro_rules! examples {
    ($($command:literal),+ $(,)?) => {
        if cfg!(target_os = "macos") {
            concat!("Examples:", $("\n  tp ", $command),+)
        } else {
            concat!("Examples:", $("\n  tp --socket PATH ", $command),+)
        }
    };
}

#[cfg(not(target_os = "macos"))]
const EXAMPLES: &str = examples!(
    "portal add - < portals.txt",
    "connect --proxy Berlin",
    "switch --proxy Paris",
    "status",
    "disconnect",
);

#[cfg(target_os = "macos")]
const EXAMPLES: &str = examples!(
    "portal add - < portals.txt",
    "subscription add - < subscription-url.txt",
    "portal search Berlin",
    "portal show Berlin",
    "connect Berlin",
    "switch \"New York\"",
    "status",
    "disconnect",
    "connect --proxy Berlin",
    "switch --proxy Paris",
    "doctor",
);

#[derive(Parser, Debug)]
#[command(
    name = "tp",
    version,
    about = "Teleport CLI for humans and agents",
    after_help = EXAMPLES
)]
pub struct Cli {
    #[command(flatten)]
    pub options: Options,

    #[command(subcommand)]
    pub command: CliCommand,
}

impl Cli {
    pub fn parse_or_exit() -> Self {
        Self::try_parse().unwrap_or_else(|error| {
            // Clap can echo a misplaced link or configuration in both errors and suggestions.
            if error.use_stderr()
                && std::env::args_os().skip(1).any(|arg| {
                    let value = arg.to_string_lossy();
                    is_sensitive(&value)
                        || value
                            .split_once('=')
                            .is_some_and(|(_, arg)| is_sensitive(arg))
                })
            {
                eprintln!("Invalid arguments. See 'tp --help'.");
                eprintln!("Use 'tp portal add -' or 'tp subscription add -' to read from stdin.");
                std::process::exit(error.exit_code());
            }
            error.exit()
        })
    }
}

pub(super) fn is_sensitive(text: &str) -> bool {
    text.contains("://") || text.contains(['\n', '\r']) || text.trim_start().starts_with(['{', '['])
}

// Reject misplaced configuration text before sending it to the daemon.
fn parse_id(text: &str) -> Result<String, &'static str> {
    if is_sensitive(text) {
        return Err("Expected an ID");
    }
    Ok(text.into())
}

#[derive(clap::Args, Debug)]
pub struct Options {
    /// Daemon socket (required outside macOS).
    #[arg(long, global = true, display_order = 100, value_name = "PATH")]
    pub socket: Option<PathBuf>,

    /// Print JSON for scripts.
    #[arg(long, global = true, display_order = 101)]
    pub json: bool,

    /// Show IDs and technical details.
    #[arg(short, long, global = true, display_order = 102)]
    pub verbose: bool,

    /// Total timeout for connection changes, portal tests, doctor and quiet status.
    #[arg(long, global = true, display_order = 103, value_name = "MS", default_value_t = DEFAULT_TIMEOUT_MS)]
    pub timeout_ms: u64,
}

#[derive(Subcommand, Debug)]
pub enum CliCommand {
    /// Show the connection and current portal.
    ///
    /// Use --verbose for cached latency and connection details. This never starts a test.
    Status {
        /// Print nothing. Exit 0 for an active VPN or proxy, 1 otherwise, or 2 if status is unavailable.
        #[arg(short, long)]
        quiet: bool,
    },
    /// Connect to a portal or use the saved selection.
    ///
    /// The default VPN mode changes system routing and requires macOS.
    #[command(after_help = if cfg!(target_os = "macos") {
        examples!("connect", "connect \"New York\"", "connect --id <id>", "connect --proxy Berlin")
    } else {
        examples!("connect --proxy Berlin", "connect --proxy --id <id>")
    })]
    Connect {
        /// Start a local SOCKS5 and HTTP proxy for apps configured to use it. Leaves system routes unchanged.
        #[arg(long)]
        proxy: bool,
        /// Exact name or ID from tp portal list --verbose.
        #[arg(conflicts_with = "id", add = Live::Portal)]
        portal: Option<String>,
        /// Match only IDs. Use this in scripts or when names repeat.
        #[arg(long, value_parser = parse_id, add = Live::PortalId)]
        id: Option<String>,
    },
    /// Switch the active connection to another portal.
    ///
    /// Use --proxy for a proxy session. Disconnect first to change modes. A failed switch can leave you disconnected.
    #[command(after_help = if cfg!(target_os = "macos") {
        examples!("switch Berlin", "switch --id <id>", "switch --proxy Paris")
    } else {
        examples!("switch --proxy Paris", "switch --proxy --id <id>")
    })]
    Switch {
        /// Switch the active local proxy to another portal.
        #[arg(long)]
        proxy: bool,
        #[command(flatten)]
        target: PortalTarget,
    },
    /// Disconnect and stop automatic reconnection.
    Disconnect,
    /// Check local components without connecting or contacting providers.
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

#[derive(clap::Args, Debug)]
pub struct PortalTarget {
    /// Exact name or ID from tp portal list --verbose.
    #[arg(required_unless_present = "id", conflicts_with = "id", add = Live::Portal)]
    pub(crate) portal: Option<String>,
    /// Match only IDs. Use this in scripts or when names repeat.
    #[arg(long, value_parser = parse_id, add = Live::PortalId)]
    pub(crate) id: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum PortalCommand {
    /// List portals and cached latency. Use --verbose for IDs and endpoints.
    List(PortalFilters),
    /// Find portals by part of a name or source, ignoring case.
    #[command(after_help = examples!("portal search berlin", "portal search vpn --sort latency --limit 5"))]
    Search {
        /// Text or emoji to find.
        #[arg(value_parser = clap::builder::NonEmptyStringValueParser::new())]
        query: String,
        #[command(flatten)]
        filters: PortalFilters,
    },
    /// Show a portal, its endpoint, connection state and last cached test.
    Show(PortalTarget),
    /// Add standalone portals from links or a configuration.
    #[command(after_help = examples!("portal add - < portals.txt"))]
    Add {
        /// Links or configuration text. Use - for stdin to keep secrets out of shell history.
        // A pasted YAML document can start with the --- marker.
        #[arg(allow_hyphen_values = true)]
        payload: String,
    },
    /// Measure latency through one or more portals.
    ///
    /// Contacts each distinct portal directly, even with the VPN active. Providers can see your
    /// network's public IP. Use tp portal list for cached measurements.
    #[command(after_help = examples!("portal test Berlin \"New York\"", "portal test --id <id> <id>"))]
    Test {
        /// Exact names or IDs from tp portal list --verbose.
        #[arg(conflicts_with = "ids", value_name = "PORTAL", add = Live::Portal)]
        portals: Vec<String>,
        /// Use only portal IDs.
        #[arg(long = "id", value_name = "ID", num_args = 1.., value_parser = parse_id, add = Live::PortalId)]
        ids: Vec<String>,
    },
    /// Delete one standalone portal by ID.
    Delete {
        /// Standalone portal ID from tp portal list --verbose.
        #[arg(value_parser = parse_id, add = Live::StandaloneId)]
        id: String,
    },
}

#[derive(clap::Args, Debug, Default)]
pub struct PortalFilters {
    /// Match the displayed source exactly, ignoring case.
    #[arg(long, add = Live::Source)]
    pub(crate) source: Option<String>,
    /// Match a protocol such as vless or trojan.
    #[arg(long, add = Live::Protocol)]
    pub(crate) protocol: Option<String>,
    /// Sort by name or fastest cached latency first.
    #[arg(long, value_enum)]
    pub(crate) sort: Option<PortalSort>,
    /// Maximum number of matching portals.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub(crate) limit: Option<u32>,
}

#[derive(clap::ValueEnum, Debug, Clone, Copy)]
pub(crate) enum PortalSort {
    Name,
    Latency,
}

#[derive(clap::Args, Debug)]
pub struct SubscriptionTarget {
    /// Exact name or ID from tp subscription list -v.
    #[arg(required_unless_present = "id", conflicts_with = "id", add = Live::Subscription)]
    pub(crate) subscription: Option<String>,
    /// Select by ID only.
    #[arg(long, value_parser = parse_id, add = Live::SubscriptionId)]
    pub(crate) id: Option<String>,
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
    #[command(after_help = examples!("subscription add - < subscription-url.txt"))]
    Add {
        /// HTTP or HTTPS URL. Use - for stdin to keep secrets out of shell history.
        url: String,
    },
    /// Fetch a subscription again and replace its cached portals.
    #[command(after_help = examples!("subscription refresh Personal", "subscription refresh --id <id>"))]
    Refresh(SubscriptionTarget),
    /// Delete one remote subscription and its cached portals.
    Delete(SubscriptionTarget),
}

#[derive(Subcommand, Debug)]
pub enum SettingsCommand {
    /// Show the saved portal, listener and log level.
    Get,
    /// Save settings for the next connection.
    #[command(after_help = examples!("settings set --portal \"New York\"", "settings set --log-level info"))]
    Set {
        /// Save an exact portal name or ID for tp connect. Leaves the current tunnel alone.
        #[arg(long, conflicts_with = "selected_node", add = Live::Portal)]
        portal: Option<String>,
        /// Save a portal by ID only, from tp portal list --verbose.
        #[arg(long, value_name = "ID", value_parser = parse_id, add = Live::PortalId)]
        selected_node: Option<String>,
        /// Base address for local listeners, e.g. 127.0.0.1:1080.
        #[arg(long, value_name = "IP:PORT")]
        socks_listen: Option<String>,
        /// Xray logging level (error, warn, info or debug).
        #[arg(long, value_name = "LEVEL", add = completion::log_levels())]
        log_level: Option<String>,
    },
}
