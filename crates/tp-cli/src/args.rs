use clap::{Parser, Subcommand};
use std::path::PathBuf;

use crate::completion::{self, CompletionCommand, Live};

const DEFAULT_TIMEOUT_MS: u64 = 30_000;

#[derive(Parser, Debug)]
#[command(
    name = "tp",
    version,
    about = "Teleport CLI for humans and agents",
    after_help = "macOS service:
  tp portal add - < portals.txt
  tp subscription add - < subscription-url.txt
  tp portal search Berlin
  tp connect Berlin

Standalone proxy (Linux or macOS):
  tp --socket PATH connect --proxy Berlin"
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
    #[command(after_help = "macOS examples:\n  tp connect\n  tp connect --proxy \"New York\"")]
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
    #[command(after_help = "macOS examples:\n  tp switch --id <id>\n  tp switch --proxy Paris")]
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
    /// Manage TCP routing for any portal. VPN mode blocks UDP/443 when rules are active.
    #[command(subcommand)]
    Routing(RoutingCommand),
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
    Show(PortalTarget),
    /// Add standalone portals from links or a configuration.
    #[command(after_help = "Example:\n  tp portal add - < portals.txt")]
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
    #[command(
        after_help = "Examples:\n  tp portal test Berlin \"New York\"\n  tp portal test --id <id> <id>"
    )]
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
pub enum RoutingCommand {
    /// Show saved provider rule sets and local rules.
    Get,
    /// Review a provider's TCP rules in order without enabling them.
    Preview(RoutingTarget),
    /// Use the reviewed set for new TCP connections on any portal. Direct can expose your IP.
    #[command(
        after_help = "Run 'tp routing preview' with these same three flags before approving."
    )]
    Approve(RoutingTarget),
    /// Disable provider rules for new TCP connections. Local rules still apply.
    Off,
    /// Add a local TCP rule before provider rules. Direct can expose your IP.
    #[command(
        after_help = "Examples:\n  tp routing add example.invalid --route block\n  tp routing add --kind geoip private --route block\n  tp routing add --kind cidr 2001:db8::/32 --route selected-proxy"
    )]
    Add(LocalRuleArgs),
    /// Remove a local TCP rule by its target, kind and route.
    Remove(LocalRuleArgs),
    /// Predict the VPN route for HTTPS over TCP/443 without DNS.
    #[command(
        after_help = "Checks active Xray rules when connected in the requested mode, otherwise saved rules. Proxy checks use only the hostname. VPN routes may depend on the destination IP. Without TLS sniffing, an active VPN ignores hostname rules."
    )]
    Check {
        /// Domain name, not a URL.
        #[arg(value_parser = parse_routing_text)]
        domain: String,
        /// Check local proxy mode instead. The VPN kill switch does not apply.
        #[arg(long)]
        proxy: bool,
    },
}

#[derive(clap::Args, Debug)]
pub struct RoutingTarget {
    /// Subscription ID from 'tp routing get'.
    #[arg(long, value_parser = parse_id, add = Live::SubscriptionId)]
    pub(crate) id: String,
    /// Subscription revision from 'tp routing get' (fetched_at_ms in JSON).
    #[arg(long)]
    pub(crate) revision: u64,
    /// Rule set number in that revision, starting at 1.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub(crate) policy: u32,
}

#[derive(clap::Args, Debug)]
pub struct LocalRuleArgs {
    /// Domain, bare GeoSite or GeoIP code, IPv4 or IPv6 address, or CIDR network.
    #[arg(value_parser = parse_routing_text)]
    pub(crate) target: String,
    /// How to match the target. 'subdomains' includes the domain itself.
    #[arg(long, value_enum, default_value_t = LocalKindArg::Exact)]
    pub(crate) kind: LocalKindArg,
    /// Shorthand for --kind subdomains.
    #[arg(long, conflicts_with = "kind")]
    pub(crate) include_subdomains: bool,
    /// Route for matching TCP traffic.
    #[arg(long, value_enum)]
    pub(crate) route: RouteArg,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub(crate) enum LocalKindArg {
    Exact,
    Subdomains,
    Geosite,
    Geoip,
    Ip,
    Cidr,
}

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub(crate) enum RouteArg {
    SelectedProxy,
    Direct,
    Block,
}

fn parse_routing_text(text: &str) -> Result<String, &'static str> {
    if text.trim().is_empty() || is_sensitive(text) {
        return Err("Expected a routing value, not a URL or configuration");
    }
    Ok(text.into())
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
