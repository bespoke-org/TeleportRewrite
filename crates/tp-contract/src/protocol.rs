//! Requests, responses, events and frames.
//!
//! Protocol design choices documented in the architecture:
//!
//! Local clients use length-prefixed JSON, which is readily inspectable in logs and with socket tools. At
//! this scale the extra bytes cost little. Connection changes and probes return [`Response::Accepted`].
//! Later replies on that request ID report the outcome. Incrementing event sequence numbers let clients
//! detect missing frames.

use serde::{Deserialize, Serialize};

use crate::error::ErrorBody;
use crate::model::{
    ConnectionView, DaemonHello, LocalRule, LogLine, NodeId, NodeSource, NodeView, Notice,
    ProbeResult, ProviderRule, ProviderSource, RouteDecision, RoutingSource, RunMode,
    SettingsPatch, SettingsView, SubscriptionId, SubscriptionView, Topic,
};

pub type RequestId = u64;
pub type EventSeq = u64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum PortalTarget {
    Portal(NodeId),
    Subscription(SubscriptionId),
}

impl PortalTarget {
    pub fn for_node(id: &NodeId, source: &NodeSource) -> Self {
        match source {
            NodeSource::Manual => Self::Portal(id.clone()),
            NodeSource::Subscription { id } => Self::Subscription(id.clone()),
        }
    }
}

/// Only an explicit subscription request may fetch a remote URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    Portal,
    Subscription,
}

/// Client to daemon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// First request on a new connection. A version mismatch returns
    /// [`crate::error::ErrorCode::InvalidRequest`].
    Hello {
        client_version: String,
        protocol_version: u32,
        /// Request local component checks. Ordinary handshakes do no extra work.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        diagnostics: bool,
    },
    /// Subscribe this connection to the listed event topics.
    Subscribe {
        topics: Vec<Topic>,
    },
    Status,
    /// The final reply contains the confirmed connection state or an error.
    Connect {
        node_id: NodeId,
        mode: RunMode,
    },
    Disconnect,
    /// A switch is a new intent. Report a failed switch without silently choosing another node.
    SwitchNode {
        node_id: NodeId,
        /// Reject a stale switch before changing the selected node or stopping the session.
        mode: RunMode,
    },
    /// Filter by source before deduplicating node IDs. Omit the source for the full catalog.
    ListNodes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<NodeSource>,
    },
    /// Stream a Probe reply per portal followed by Ok.
    ProbeNodes {
        node_ids: Vec<NodeId>,
    },
    /// Read cached measurements without scheduling work.
    CachedProbes {
        node_ids: Vec<NodeId>,
    },
    GetSettings,
    PatchSettings {
        patch: SettingsPatch,
    },
    ListSubscriptions {
        /// Omit announcements, provider links and usage when only source names and IDs are needed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        summary: bool,
    },
    ShareLink {
        target: PortalTarget,
    },
    AddSubscription {
        url: String,
    },
    /// Match the exact trimmed URL, including its path and query. Never refresh an existing row.
    ImportSubscriptionIfMissing {
        url: String,
    },
    /// Import a single link with ordinary transport defaults, without replacing existing portals.
    ImportLinkIfMissing {
        kind: LinkKind,
        link: String,
    },
    GetRouting,
    SetRoutingSource {
        // A missing field must never mean Off.
        #[serde(deserialize_with = "Deserialize::deserialize")]
        source: Option<RoutingSource>,
    },
    ListProviderRules {
        source: RoutingSource,
        offset: u32,
    },
    AddLocalRule {
        rule: LocalRule,
    },
    RemoveLocalRules {
        rules: Vec<LocalRule>,
    },
    CheckDomain {
        domain: String,
        mode: RunMode,
    },
    RefreshSubscription {
        id: SubscriptionId,
    },
    /// Remove one standalone import. Subscription nodes are managed by their provider.
    DeleteNode {
        node_id: NodeId,
    },
    DeleteSubscription {
        id: SubscriptionId,
    },
    /// Parse pasted subscriptions or share links and add the nodes to the local manual catalog.
    ///
    /// This local entry point lets users import provider text and share links using tp-subs' four-format
    /// detection. Fetching remote data uses the separate SubscriptionFetch capability.
    ///
    /// Empty payloads or input with no parseable nodes return InvalidRequest.
    ImportNodes {
        payload: String,
    },
    /// Like ImportNodes, but do not change what an existing or stale selection points to.
    ImportLegacyPortal {
        payload: String,
    },
    TailLogs {
        lines: u32,
    },
}

/// Daemon reply to a client request.
///
/// Serde's internally tagged `result` supports struct variants and newtype variants containing structs or
/// maps. A newtype containing a sequence, such as `Nodes(Vec<NodeView>)`, compiles but fails to serialize at
/// runtime. Use struct variants for collections. tests/wire.rs round-trips all variants to catch
/// regressions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Hello(DaemonHello),
    Subscribed {
        topics: Vec<Topic>,
    },
    Status(ConnectionView),
    Nodes {
        nodes: Vec<NodeView>,
    },
    Probes {
        results: Vec<ProbeResult>,
    },
    Settings(SettingsView),
    Routing {
        sources: Vec<ProviderSource>,
        local_rules: Vec<LocalRule>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sources_omitted: bool,
        /// The saved rules may differ from the active session’s rules.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unconfirmed: bool,
    },
    ProviderRules {
        rules: Vec<ProviderRule>,
        total: u32,
    },
    DomainCheck {
        decision: RouteDecision,
    },
    Subscriptions {
        subscriptions: Vec<SubscriptionView>,
    },
    /// Contains credentials. Never broadcast or record in logs.
    ShareLink {
        link: String,
    },
    Logs {
        logs: Vec<LogLine>,
    },
    /// Newly imported standalone nodes in input order, excluding duplicates.
    NodesImported {
        ids: Vec<NodeId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
    },
    SubscriptionAdded {
        id: SubscriptionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
    },
    /// Nothing was imported. Do not expose the matched subscription or its URL.
    SubscriptionAlreadyPresent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
    },
    /// One manual measurement. Background measurements are events only.
    Probe {
        sample: ProbeResult,
    },
    /// The request remains open for further replies under this ID.
    Accepted,
    /// Terminal success. A partial subscription refresh reports skipped profiles here.
    Ok {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
    },
}

/// Tagged outcomes allow TypeScript clients to narrow the result type directly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Ok { response: Response },
    Error { error: ErrorBody },
}

impl Outcome {
    pub fn ok(response: Response) -> Self {
        Outcome::Ok { response }
    }

    pub fn error(error: ErrorBody) -> Self {
        Outcome::Error { error }
    }
}

/// Unsolicited daemon-to-client events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    State { view: ConnectionView },
    Log { line: LogLine },
    Probe { result: ProbeResult },
    Notice { notice: Notice },
}

impl Event {
    pub const fn topic(&self) -> Topic {
        match self {
            Event::State { .. } => Topic::State,
            Event::Log { .. } => Topic::Log,
            Event::Probe { .. } => Topic::Probe,
            Event::Notice { .. } => Topic::Notice,
        }
    }
}

/// Three kinds of frames share one connection. `kind` identifies the variant; tp-ipc adds the length
/// prefix.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Frame {
    Request { id: RequestId, request: Request },
    Response { id: RequestId, outcome: Outcome },
    Event { seq: EventSeq, event: Event },
}

impl Frame {
    pub fn request(id: RequestId, request: Request) -> Self {
        Frame::Request { id, request }
    }

    pub fn response(id: RequestId, outcome: Outcome) -> Self {
        Frame::Response { id, outcome }
    }

    pub fn event(seq: EventSeq, event: Event) -> Self {
        Frame::Event { seq, event }
    }
}
