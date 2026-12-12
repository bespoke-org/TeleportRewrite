import Foundation

enum DaemonProtocolError: Error {
    case invalidLength, unexpectedFrame, handshakeTimeout
}

struct DaemonRequest: Encodable, Sendable {
    let kind = "request"
    let id: UInt64
    private let request: Body

    private struct Body: Encodable, Sendable {
        let op: String
        var clientVersion: String?
        var protocolVersion: UInt32?
        var topics: [String]?
        var patch: [String: String]?
        var nodeID: String?
        var mode: RunMode?

        private enum CodingKeys: String, CodingKey {
            case op, topics, patch, mode
            case clientVersion = "client_version"
            case protocolVersion = "protocol_version"
            case nodeID = "node_id"
        }
    }

    static func hello(_ version: String) -> Self {
        Self(id: 1, request: Body(op: "hello", clientVersion: version, protocolVersion: 1))
    }
    static let subscribe = Self(id: 2, request: Body(op: "subscribe", topics: ["state", "notice"]))
    static let status = Self(id: 3, request: Body(op: "status"))
    static let listNodes = Self(id: 4, request: Body(op: "list_nodes"))
    static let getSettings = Self(id: 5, request: Body(op: "get_settings"))
    static let listSubscriptions = Self(id: 10, request: Body(op: "list_subscriptions"))

    static func change(_ change: ConnectionChange) -> Self {
        switch change {
        case .save(let id):
            Self(id: 6, request: Body(op: "patch_settings", patch: ["selected_node": id]))
        case .switchTo(let id): Self(id: 7, request: Body(op: "switch_node", nodeID: id))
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
        case hello, subscribed
        case status(ConnectionSnapshot)
        case nodes([Destination])
        case subscriptionHosts([String: String])
        case settings(String?)
        case ok, accepted

        private enum CodingKeys: String, CodingKey {
            case result, topics, nodes, subscriptions
            case protocolVersion = "protocol_version"
            case selectedNode = "selected_node"
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            switch try values.decode(String.self, forKey: .result) {
            case "hello" where try values.decode(UInt32.self, forKey: .protocolVersion) == 1:
                self = .hello
            case "subscribed"
            where try values.decode([String].self, forKey: .topics).contains("state"):
                self = .subscribed
            case "status":
                self = .status(try ConnectionSnapshot(from: decoder))
            case "nodes":
                self = .nodes(try values.decode([Destination].self, forKey: .nodes))
            case "subscriptions":
                struct Subscription: Decodable {
                    let id: String
                    let url: String
                }
                // Subscription links can contain credentials. Only keep the host for display.
                let subscriptions = try values.decode([Subscription].self, forKey: .subscriptions)
                var hosts = [String: String]()
                for subscription in subscriptions {
                    hosts[subscription.id] = URLComponents(string: subscription.url)?.host
                }
                self = .subscriptionHosts(hosts)
            case "settings":
                self = .settings(try values.decodeIfPresent(String.self, forKey: .selectedNode))
            case "ok": self = .ok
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
