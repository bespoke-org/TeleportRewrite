import Foundation

package enum DaemonProtocolError: Error {
    case invalidLength, unexpectedFrame, timeout, unsupportedOperation
}

struct DaemonRequest: Encodable, Sendable {
    let kind = "request"
    let id: UInt64
    private let request: Body

    private struct Patch: Encodable, Sendable {
        var selectedNode: String?
        var killSwitch: Bool?
        private enum CodingKeys: String, CodingKey {
            case selectedNode = "selected_node"
            case killSwitch = "kill_switch"
        }
    }

    // ListNodes omits an absent filter. SetRoutingSource sends an explicit null for Off.
    private enum Source: Encodable, Sendable {
        case destination(Destination.Source)
        case routing(RoutingSource?)

        func encode(to encoder: Encoder) throws {
            switch self {
            case .destination(let source): try source.encode(to: encoder)
            case .routing(let source): try source.encode(to: encoder)
            }
        }
    }

    private struct Body: Encodable, Sendable {
        let op: String
        var clientVersion: String?
        var protocolVersion: UInt32?
        var diagnostics: Bool?
        var topics: [String]?
        var nodeIDs: [String]?
        var source: Source?
        var patch: Patch?
        var nodeID: String?
        var mode: RunMode?
        var kind: PortalTarget.Kind?
        var link: String?
        var payload: String?
        var url: String?
        var id: String?
        var target: PortalTarget?
        var offset: UInt32?
        var rule: LocalRule?
        var rules: [LocalRule]?
        var domain: String?

        private enum CodingKeys: String, CodingKey {
            case op, diagnostics, topics, target, source, patch, mode, kind, link, payload, url, id,
                offset, rule, rules, domain
            case clientVersion = "client_version"
            case protocolVersion = "protocol_version"
            case nodeID = "node_id"
            case nodeIDs = "node_ids"
        }
    }

    static func hello(_ version: String, diagnostics: Bool = false) -> Self {
        Self(
            id: 1,
            request: Body(
                op: "hello", clientVersion: version, protocolVersion: DaemonProtocol.version,
                diagnostics: diagnostics ? true : nil))
    }
    static let subscribe = Self(id: 2, request: Body(op: "subscribe", topics: ["state", "notice"]))
    static let status = Self(id: 3, request: Body(op: "status"))
    static let getSettings = Self(id: 5, request: Body(op: "get_settings"))
    static let listSubscriptions = Self(id: 10, request: Body(op: "list_subscriptions"))

    static func listNodes(source: Destination.Source? = nil) -> Self {
        Self(id: 4, request: Body(op: "list_nodes", source: source.map(Source.destination)))
    }

    static func probeNodes(_ ids: [String]) -> Self {
        Self(id: 20, request: Body(op: "probe_nodes", nodeIDs: ids))
    }

    static func cachedProbes(_ ids: [String]) -> Self {
        Self(id: 17, request: Body(op: "cached_probes", nodeIDs: ids))
    }

    static func shareLink(_ target: PortalTarget) -> Self {
        Self(id: 18, request: Body(op: "share_link", target: target))
    }

    static func importLegacyPortal(_ link: String) -> Self {
        Self(id: 29, request: Body(op: "import_legacy_portal", payload: link))
    }

    static func importSubscriptionIfMissing(_ url: String) -> Self {
        Self(id: 28, request: Body(op: "import_subscription_if_missing", url: url))
    }

    static func importLinkIfMissing(_ link: String, kind: PortalTarget.Kind) -> Self {
        Self(id: 30, request: Body(op: "import_link_if_missing", kind: kind, link: link))
    }

    static func portal(_ change: PortalChange) -> Self {
        switch change {
        case .importNode(let link):
            Self(id: 11, request: Body(op: "import_nodes", payload: link))
        case .addSubscription(let url):
            Self(id: 12, request: Body(op: "add_subscription", url: url))
        case .refreshSubscription(let id):
            Self(id: 13, request: Body(op: "refresh_subscription", id: id))
        case .deleteNode(let id):
            Self(id: 14, request: Body(op: "delete_node", nodeID: id))
        case .deleteSubscription(let id):
            Self(id: 15, request: Body(op: "delete_subscription", id: id))
        }
    }

    static let getRouting = Self(id: 22, request: Body(op: "get_routing"))

    static func setRoutingSource(_ source: RoutingSource?) -> Self {
        Self(id: 23, request: Body(op: "set_routing_source", source: .routing(source)))
    }

    static func listProviderRules(source: RoutingSource, offset: UInt32) -> Self {
        Self(
            id: 24,
            request: Body(op: "list_provider_rules", source: .routing(source), offset: offset))
    }

    static func addLocalRule(_ rule: LocalRule) -> Self {
        Self(id: 25, request: Body(op: "add_local_rule", rule: rule))
    }

    static func removeLocalRules(_ rules: [LocalRule]) -> Self {
        Self(id: 26, request: Body(op: "remove_local_rules", rules: rules))
    }

    static func checkDomain(_ domain: String, mode: RunMode) -> Self {
        Self(id: 27, request: Body(op: "check_domain", mode: mode, domain: domain))
    }

    static func killSwitch(_ enabled: Bool) -> Self {
        Self(id: 21, request: Body(op: "patch_settings", patch: Patch(killSwitch: enabled)))
    }

    static func change(_ change: ConnectionChange) -> Self {
        switch change {
        case .save(let id):
            Self(id: 6, request: Body(op: "patch_settings", patch: Patch(selectedNode: id)))
        case .switchTo(let id):
            Self(id: 7, request: Body(op: "switch_node", nodeID: id, mode: .tun))
        case .connect(let id): Self(id: 8, request: Body(op: "connect", nodeID: id, mode: .tun))
        case .disconnect: Self(id: 9, request: Body(op: "disconnect"))
        }
    }

    func frame() throws -> Data {
        let body = try JSONEncoder().encode(self)
        guard body.count <= DaemonProtocol.maximumLength else {
            throw DaemonProtocolError.invalidLength
        }
        var length = UInt32(body.count).bigEndian
        return withUnsafeBytes(of: &length) { Data($0) } + body
    }
}

enum DaemonProtocol {
    static let version: UInt32 = 19
    static let maximumLength = 1_024 * 1_024

    static func payloadLength(_ prefix: Data) throws -> Int {
        guard prefix.count == 4 else { throw DaemonProtocolError.invalidLength }
        let length = prefix.reduce(0) { ($0 << 8) | Int($1) }
        guard (1...maximumLength).contains(length) else { throw DaemonProtocolError.invalidLength }
        return length
    }
}

struct IncomingFrame: Decodable {
    enum Kind: String, Decodable { case response, event }

    let kind: Kind
    let id: UInt64?
    let outcome: Outcome?
    let event: Event?

    struct Outcome: Decodable {
        enum Status: String, Decodable { case ok, error }

        let status: Status
        let response: Reply?
        let error: DaemonFailure?
    }

    enum Reply: Decodable {
        case hello(Set<PortalCapability>, version: String?, pid: Int32?, helperReady: Bool?)
        case subscribed
        case probe(ProbeResult)
        case status(ConnectionSnapshot)
        case nodes([Destination])
        case probes([ProbeResult])
        case subscriptions([PortalSubscription])
        case routing(Routing)
        case providerRules(ProviderRules)
        case domainCheck(RouteDecision)
        case settings(String?)
        case nodesImported([String], hasWarning: Bool)
        case subscriptionAdded(String, hasWarning: Bool)
        case subscriptionAlreadyPresent(hasWarning: Bool)
        case shareLink(String)
        case ok(hasWarning: Bool)
        case accepted

        private enum CodingKeys: String, CodingKey {
            case result, warning, sample, link, results, topics, nodes, subscriptions, capabilities,
                ids, id, decision
            case protocolVersion = "protocol_version"
            case daemonVersion = "daemon_version"
            case pid, diagnostics
            case helperAvailable = "helper_available"
            case selectedNode = "selected_node"
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            func hasWarning() throws -> Bool {
                try values.decodeIfPresent(String.self, forKey: .warning) != nil
            }
            switch try values.decode(String.self, forKey: .result) {
            case "hello"
            where try values.decode(UInt32.self, forKey: .protocolVersion) == DaemonProtocol.version:
                let capabilities = try values.decode([String].self, forKey: .capabilities)
                let diagnostics =
                    try values.contains(.diagnostics)
                    ? values.nestedContainer(keyedBy: CodingKeys.self, forKey: .diagnostics) : nil
                self = .hello(
                    Set(capabilities.compactMap(PortalCapability.init(rawValue:))),
                    version: try values.decodeIfPresent(String.self, forKey: .daemonVersion),
                    pid: try values.decodeIfPresent(Int32.self, forKey: .pid),
                    helperReady: try diagnostics?.decodeIfPresent(
                        Bool.self, forKey: .helperAvailable))
            case "subscribed"
            where try values.decode([String].self, forKey: .topics).contains("state"):
                self = .subscribed
            case "probe": self = .probe(try values.decode(ProbeResult.self, forKey: .sample))
            case "status":
                self = .status(try ConnectionSnapshot(from: decoder))
            case "probes": self = .probes(try values.decode([ProbeResult].self, forKey: .results))
            case "nodes":
                self = .nodes(try values.decode([Destination].self, forKey: .nodes))
            case "subscriptions":
                self = .subscriptions(
                    try values.decode([PortalSubscription].self, forKey: .subscriptions))
            case "routing": self = .routing(try Routing(from: decoder))
            case "provider_rules": self = .providerRules(try ProviderRules(from: decoder))
            case "domain_check":
                self = .domainCheck(try values.decode(RouteDecision.self, forKey: .decision))
            case "settings":
                self = .settings(try values.decodeIfPresent(String.self, forKey: .selectedNode))
            case "nodes_imported":
                self = .nodesImported(
                    try values.decode([String].self, forKey: .ids), hasWarning: try hasWarning())
            case "subscription_added":
                self = .subscriptionAdded(
                    try values.decode(String.self, forKey: .id), hasWarning: try hasWarning())
            case "subscription_already_present":
                self = .subscriptionAlreadyPresent(hasWarning: try hasWarning())
            case "share_link":
                self = .shareLink(try values.decode(String.self, forKey: .link))
            case "ok": self = .ok(hasWarning: try hasWarning())
            case "accepted": self = .accepted
            default:
                throw DaemonProtocolError.unexpectedFrame
            }
        }
    }

    enum Event: Decodable {
        case state(ConnectionSnapshot)
        case errorNotice
        case datapathWarning
        case other

        private enum Keys: CodingKey { case event, view, notice, severity, code }

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: Keys.self)
            switch try fields.decode(String.self, forKey: .event) {
            case "state":
                self = .state(try fields.decode(ConnectionSnapshot.self, forKey: .view))
            case "notice":
                let notice = try fields.nestedContainer(keyedBy: Keys.self, forKey: .notice)
                switch try notice.decode(String.self, forKey: .severity) {
                case "error": self = .errorNotice
                case "warning":
                    let code = try notice.decodeIfPresent(String.self, forKey: .code)
                    self = code == "datapath_unavailable" ? .datapathWarning : .other
                default: self = .other
                }
            default: self = .other
            }
        }
    }

    func reply(to request: DaemonRequest) throws -> Reply {
        guard kind == .response, id == request.id, let outcome else {
            throw DaemonProtocolError.unexpectedFrame
        }
        switch outcome.status {
        case .ok:
            guard let reply = outcome.response else { throw DaemonProtocolError.unexpectedFrame }
            return reply
        case .error:
            guard let error = outcome.error else { throw DaemonProtocolError.unexpectedFrame }
            throw error
        }
    }

    func subscriptionEvent() throws -> Event {
        guard kind == .event, let event else { throw DaemonProtocolError.unexpectedFrame }
        return event
    }
}
