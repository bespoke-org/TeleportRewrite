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

    private struct Body: Encodable, Sendable {
        let op: String
        var clientVersion: String?
        var protocolVersion: UInt32?
        var topics: [String]?
        var nodeIDs: [String]?
        var source: Destination.Source?
        var patch: Patch?
        var nodeID: String?
        var mode: RunMode?
        var payload: String?
        var url: String?
        var id: String?
        var target: PortalTarget?
        var enabled: Bool?
        var fetchedAtMs: UInt64?

        private enum CodingKeys: String, CodingKey {
            case op, topics, target, source, patch, mode, payload, url, id
            case enabled
            case fetchedAtMs = "fetched_at_ms"
            case clientVersion = "client_version"
            case protocolVersion = "protocol_version"
            case nodeID = "node_id"
            case nodeIDs = "node_ids"
        }
    }

    static func hello(_ version: String) -> Self {
        Self(
            id: 1,
            request: Body(
                op: "hello", clientVersion: version, protocolVersion: DaemonProtocol.version))
    }
    static let subscribe = Self(id: 2, request: Body(op: "subscribe", topics: ["state", "notice"]))
    static let status = Self(id: 3, request: Body(op: "status"))
    static let getSettings = Self(id: 5, request: Body(op: "get_settings"))
    static let listSubscriptions = Self(id: 10, request: Body(op: "list_subscriptions"))

    static func listNodes(source: Destination.Source? = nil) -> Self {
        Self(id: 4, request: Body(op: "list_nodes", source: source))
    }

    var followsSubscription: Bool { request.op == "status" }

    static func probeNodes(_ ids: [String]) -> Self {
        Self(id: 20, request: Body(op: "probe_nodes", nodeIDs: ids))
    }

    static func cachedProbes(_ ids: [String]) -> Self {
        Self(id: 17, request: Body(op: "cached_probes", nodeIDs: ids))
    }

    static func shareLink(_ target: PortalTarget) -> Self {
        Self(id: 18, request: Body(op: "share_link", target: target))
    }

    static func portal(_ change: PortalChange) -> Self {
        switch change {
        case .importNode(let link):
            Self(id: 11, request: Body(op: "import_nodes", payload: link))
        case .addSubscription(let url):
            Self(id: 12, request: Body(op: "add_subscription", url: url))
        case .refreshSubscription(let id):
            Self(id: 13, request: Body(op: "refresh_subscription", id: id))
        case .setTcpRouting(let id, let enabled, let fetchedAtMs):
            Self(
                id: 22,
                request: Body(
                    op: "set_subscription_tcp_routing", id: id, enabled: enabled,
                    fetchedAtMs: fetchedAtMs))
        case .deleteNode(let id):
            Self(id: 14, request: Body(op: "delete_node", nodeID: id))
        case .deleteSubscription(let id):
            Self(id: 15, request: Body(op: "delete_subscription", id: id))
        }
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
    static let version: UInt32 = 12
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
        case hello(Set<PortalCapability>)
        case subscribed
        case probe(ProbeResult)
        case status(ConnectionSnapshot)
        case nodes([Destination])
        case probes([ProbeResult])
        case subscriptions([PortalSubscription])
        case settings(String?)
        case nodesImported([String])
        case subscriptionAdded(String)
        case shareLink(String)
        case ok(hasWarning: Bool)
        case accepted

        private enum CodingKeys: String, CodingKey {
            case result, warning, sample, link, results, topics, nodes, subscriptions, capabilities,
                ids, id
            case protocolVersion = "protocol_version"
            case selectedNode = "selected_node"
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            switch try values.decode(String.self, forKey: .result) {
            case "hello"
            where try values.decode(UInt32.self, forKey: .protocolVersion) == DaemonProtocol.version:
                let capabilities = try values.decode([String].self, forKey: .capabilities)
                self = .hello(Set(capabilities.compactMap(PortalCapability.init(rawValue:))))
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
            case "settings":
                self = .settings(try values.decodeIfPresent(String.self, forKey: .selectedNode))
            case "nodes_imported":
                self = .nodesImported(try values.decode([String].self, forKey: .ids))
            case "subscription_added":
                self = .subscriptionAdded(try values.decode(String.self, forKey: .id))
            case "share_link":
                self = .shareLink(try values.decode(String.self, forKey: .link))
            case "ok":
                self = .ok(
                    hasWarning: try values.decodeIfPresent(String.self, forKey: .warning) != nil)
            case "accepted": self = .accepted
            default:
                throw DaemonProtocolError.unexpectedFrame
            }
        }
    }

    enum Event: Decodable {
        case state(ConnectionSnapshot)
        case errorNotice
        case other

        private enum Keys: CodingKey { case event, view, notice, severity }

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: Keys.self)
            switch try fields.decode(String.self, forKey: .event) {
            case "state":
                self = .state(try fields.decode(ConnectionSnapshot.self, forKey: .view))
            case "notice":
                let notice = try fields.nestedContainer(keyedBy: Keys.self, forKey: .notice)
                self =
                    try notice.decode(String.self, forKey: .severity) == "error"
                    ? .errorNotice : .other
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
