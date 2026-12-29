//! Domain model and wire representations.
//!
//! Represent missing data as `None`. Using zero, an empty string, or the last frame's value hides whether a
//! value is known. A missing sample does not imply zero traffic.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TcpRule {
    pub matcher: TcpMatch,
    pub action: TcpAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TcpMatch {
    Domains(Vec<String>),
    Ips(Vec<String>),
    BitTorrent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TcpAction {
    Portal,
    Direct,
    DirectIp,
    Block,
    BlockHttp,
}

/// Epoch milliseconds, clamped to meet the positive sample timestamp requirement.
pub fn timestamp_ms(time: std::time::SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
        .max(1)
}

/// Kernel default routers on the single interface used by Xray and the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhysicalUplink {
    pub interface: String,
    pub ipv4: Option<std::net::Ipv4Addr>,
    pub ipv6: Option<std::net::Ipv6Addr>,
}

/// Physical connections required by a pinned Xray peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerTransport {
    Tcp,
    Udp,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TunnelPeer {
    pub address: std::net::SocketAddr,
    pub transport: PeerTransport,
}

impl TunnelPeer {
    /// Check before replacing a working tunnel and again at the helper boundary.
    pub fn validate(peers: &[Self]) -> Result<(), crate::error::ErrorBody> {
        if peers.is_empty()
            || peers.len() > 256
            || peers.iter().any(|peer| {
                let ip = peer.address.ip();
                ip.is_unspecified() || ip.is_multicast() || matches!(peer.address.port(), 0 | 53)
            })
        {
            return Err(crate::error::conflict(
                "Unsupported kill switch endpoint list",
            ));
        }
        Ok(())
    }
}

/// Settings for the first phase of TUN setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunUpArgs {
    pub physical: PhysicalUplink,
    pub addresses: Vec<String>,
    pub mtu: u16,
    /// Install via the physical gateway before the default routes at commit.
    pub bypass_routes: Vec<String>,
    /// Install on commit, via the TUN interface.
    pub default_routes: Vec<String>,
    pub dns_servers: Vec<String>,
}

/// Reference to an established TUN session (ID and interface).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub id: String,
    pub interface: String,
}

/// Stable node ID. A subscription refresh can reorder nodes, so an index would no longer identify the same
/// server.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NodeId(String);

impl NodeId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for NodeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SubscriptionId(String);

impl SubscriptionId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SubscriptionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Clients request a specific mode. A failed VPN request must never fall back to a local proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    /// Unprivileged loopback SOCKS5 and HTTP proxy.
    Proxy,
    /// macOS utun inbound using the privileged helper.
    Tun,
}

/// User-visible connection stage. Automatic recovery spans several core lifecycle states.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Disconnected,
    Connecting,
    WaitingForNetwork,
    Reconnecting,
    Connected,
    Disconnecting,
}

impl Stage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disconnected => "disconnected",
            Self::Connecting => "connecting",
            Self::WaitingForNetwork => "waiting_for_network",
            Self::Reconnecting => "reconnecting",
            Self::Connected => "connected",
            Self::Disconnecting => "disconnecting",
        }
    }
}

/// A substage of Connecting identifies which step is taking time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectPhase {
    /// Generate and save the configuration.
    PreparingConfig,
    /// Launch the core process.
    StartingCore,
    /// Await actual readiness (SOCKS accepts connections in proxy mode; routes committed in TUN mode).
    AwaitingReady,
    /// Final TUN step: take over the default routes.
    CommittingRoutes,
}

impl ConnectPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            ConnectPhase::PreparingConfig => "preparing_config",
            ConnectPhase::StartingCore => "starting_core",
            ConnectPhase::AwaitingReady => "awaiting_ready",
            ConnectPhase::CommittingRoutes => "committing_routes",
        }
    }
}

/// Observed data-path process information. Optional fields distinguish a missing process from PID zero.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatapathView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// Actual output of `xray version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Time when the core confirmed readiness (epoch milliseconds). Use this to calculate startup duration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_at_ms: Option<u64>,
}

/// Traffic in bytes from Xray StatsService. If `RuntimeSnapshot.stats` is None, display the value as
/// unsampled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsView {
    pub uplink_bytes: u64,
    pub downlink_bytes: u64,
    /// Sample timestamp. Construction requires a positive value.
    pub sampled_at_ms: u64,
}

/// Armed while connected, blocking direct traffic in every other stage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KillSwitch {
    #[default]
    Off,
    Enabled,
    Armed,
    Unknown,
}

impl KillSwitch {
    pub fn requires_release(self) -> bool {
        matches!(self, Self::Armed | Self::Unknown)
    }
    fn off(&self) -> bool {
        *self == Self::Off
    }
}

/// Connection snapshot carried by `Event::State`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionView {
    #[serde(default, skip_serializing_if = "KillSwitch::off")]
    pub kill_switch: KillSwitch,
    pub stage: Stage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<ConnectPhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<RunMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_since_ms: Option<u64>,
    #[serde(default)]
    pub datapath: DatapathView,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<StatsView>,
    /// Last observed failure. Do not replace it with a success message on a later start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<crate::error::ErrorBody>,
}

impl Default for ConnectionView {
    fn default() -> Self {
        Self {
            stage: Stage::Disconnected,
            kill_switch: KillSwitch::Off,
            phase: None,
            mode: None,
            node_id: None,
            connected_since_ms: None,
            datapath: DatapathView::default(),
            stats: None,
            last_error: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

impl LogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub ts_ms: u64,
    pub level: LogLevel,
    /// Crate or module that produced the log entry.
    pub target: String,
    pub message: String,
}

/// Node origin, for distinguishing subscriptions from manual entries in the UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeSource {
    Subscription { id: SubscriptionId },
    Manual,
}

/// Node view with a parsed host:port endpoint. Nodes without a valid endpoint are omitted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeView {
    pub id: NodeId,
    pub name: String,
    /// Upstream protocol name (vless, vmess, trojan, ss, freedom, etc.).
    pub protocol: String,
    pub endpoint: String,
    /// Implicit for a manual-only list. The picker always receives the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<NodeSource>,
    /// Only requested by the manual-only list. The link requires a separate request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shareable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeResult>,
}

/// Exactly one result field is present: measured time to first byte or a specific failure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub node_id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttfb_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<crate::error::ErrorBody>,
    pub at_ms: u64,
}

impl ProbeResult {
    pub fn measured(node_id: NodeId, ttfb_ms: u32, at_ms: u64) -> Self {
        Self {
            node_id,
            ttfb_ms: Some(ttfb_ms),
            error: None,
            at_ms,
        }
    }

    pub fn failed(node_id: NodeId, error: crate::error::ErrorBody, at_ms: u64) -> Self {
        Self {
            node_id,
            ttfb_ms: None,
            error: Some(error),
            at_ms,
        }
    }

    /// Check consistency in tests. Production paths should use the constructors.
    pub fn is_consistent(&self) -> bool {
        self.ttfb_ms.is_some() != self.error.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub severity: NoticeSeverity,
    pub code: crate::error::ErrorCode,
    pub message: String,
    pub at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionUsage {
    pub used_bytes: Option<i64>,
    /// An explicit zero means unlimited. An absent total means unknown.
    pub total_bytes: Option<i64>,
    pub expires_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoutingSource {
    pub id: SubscriptionId,
    pub fetched_at_ms: u64,
    /// One-based and meaningful only at this subscription revision.
    pub policy: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSource {
    pub source: RoutingSource,
    /// First portal in a set. Omitted from the label for single-policy providers.
    pub portal: Option<String>,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    SelectedProxy,
    Direct,
    Block,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalRule {
    pub kind: LocalKind,
    pub target: String,
    pub route: Route,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalKind {
    Exact,
    Subdomains,
    Geosite,
    Geoip,
    Ip,
    Cidr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleKind {
    Exact,
    Subdomains,
    Contains,
    Geosite,
    Geoip,
    Ip,
    Cidr,
    Protocol,
}

impl From<LocalKind> for RuleKind {
    fn from(kind: LocalKind) -> Self {
        match kind {
            LocalKind::Exact => Self::Exact,
            LocalKind::Subdomains => Self::Subdomains,
            LocalKind::Geosite => Self::Geosite,
            LocalKind::Geoip => Self::Geoip,
            LocalKind::Ip => Self::Ip,
            LocalKind::Cidr => Self::Cidr,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRule {
    pub target: String,
    pub kind: RuleKind,
    pub route: Route,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleOrigin {
    Xray,
    DependsOnIp,
    Local,
    Provider,
    Default,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDecision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RoutingSource>,
    pub route: Option<Route>,
    pub origin: RuleOrigin,
    pub matched: Option<String>,
    pub overrides: Option<Route>,
    pub protected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionView {
    pub id: SubscriptionId,
    /// Keep the supplied URL, including its token, in the local file. Do not log it.
    pub url: String,
    pub node_count: u32,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsView {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub kill_switch: bool,
    /// Loopback address for the SOCKS and HTTP proxy.
    pub socks_listen: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_node: Option<NodeId>,
    pub log_level: LogLevel,
}

impl Default for SettingsView {
    fn default() -> Self {
        Self {
            kill_switch: false,
            socks_listen: "127.0.0.1:1080".to_string(),
            selected_node: None,
            log_level: LogLevel::Info,
        }
    }
}

/// Patch only fields that are Some, so older clients do not overwrite newer settings they have never read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kill_switch: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socks_listen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_node: Option<NodeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_level: Option<LogLevel>,
}

/// Daemon identity reported in the UI, including its actual PID and version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonHello {
    pub daemon_version: String,
    pub protocol_version: u32,
    pub capabilities: Vec<Capability>,
    pub pid: u32,
    pub started_at_ms: u64,
    /// Present only on an explicit diagnostic handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<DaemonDiagnostics>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonDiagnostics {
    pub portal_count: usize,
    pub xray_available: bool,
    /// Standalone daemons never contact the system helper for diagnostics.
    pub helper_available: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ProxyMode,
    TunMode,
    Stats,
    Probe,
    ProbeCache,
    /// Parse subscription text from a local file and list its nodes.
    Subscriptions,
    /// Fetch and refresh HTTP(S) subscriptions using tp-daemon's add_subscription and refresh_subscription
    /// with /usr/bin/curl.
    ///
    /// Local parsing and remote refresh are separate user actions. Independent flags let the UI expose each
    /// one accurately.
    SubscriptionFetch,
    /// Import a remote subscription without duplicating an existing URL on retry.
    ImportSubscriptionIfMissing,
    GetRouting,
    SetRoutingSource,
    ListProviderRules,
    AddLocalRule,
    RemoveLocalRules,
    CheckDomain,
    /// Parse pasted subscription text or share links and save them to the local catalog via
    /// `Request::ImportNodes`.
    ///
    /// Listing existing subscriptions, fetching remote sources and importing pasted nodes correspond to
    /// three separate UI actions. Importing pasted nodes runs locally.
    NodeImport,
    /// Reject ambiguous portal IDs instead of treating them as successful imports.
    ImportLegacyPortal,
    /// Import one share link or HTTP(S) subscription with retry-safe duplicate checks.
    ImportLinkIfMissing,
    /// Remove a standalone import or a remote subscription.
    PortalDeletion,
    /// Export a single standalone portal or a whole remote subscription on request.
    PortalSharing,
    KillSwitch,
}

/// Subscription topics. Sending only requested event types reduces unnecessary work and power consumption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    State,
    Log,
    Probe,
    Notice,
}

pub const ALL_TOPICS: [Topic; 4] = [Topic::State, Topic::Log, Topic::Probe, Topic::Notice];
