import Foundation

enum StatusProtocolError: Error {
    case invalidLength, unexpectedFrame, handshakeTimeout
}

enum StatusRequest: UInt64 {
    case hello = 1, subscribe, status, listNodes

    func frame(clientVersion: String) throws -> Data {
        struct Request: Encodable {
            let op: String
            var client_version: String?
            var protocol_version: UInt32?
            var topics: [String]?
        }
        struct Frame: Encodable {
            let kind = "request"
            let id: UInt64
            let request: Request
        }

        let request: Request = switch self {
        case .hello: Request(op: "hello", client_version: clientVersion, protocol_version: 1)
        case .subscribe: Request(op: "subscribe", topics: ["state"])
        case .status: Request(op: "status")
        case .listNodes: Request(op: "list_nodes")
        }
        let body = try JSONEncoder().encode(Frame(id: rawValue, request: request))
        guard body.count <= StatusProtocol.maximumLength else { throw StatusProtocolError.invalidLength }
        var length = UInt32(body.count).bigEndian
        return withUnsafeBytes(of: &length) { Data($0) } + body
    }
}

enum StatusProtocol {
    static let maximumLength = 1_024 * 1_024

    static func payloadLength(_ prefix: Data) throws -> Int {
        guard prefix.count == 4 else { throw StatusProtocolError.invalidLength }
        let length = prefix.reduce(0) { ($0 << 8) | Int($1) }
        guard (1...maximumLength).contains(length) else { throw StatusProtocolError.invalidLength }
        return length
    }
}

struct IncomingFrame: Decodable {
    let kind: String
    let id: UInt64?
    let outcome: Outcome?
    let event: Event?

    struct Outcome: Decodable {
        let status: String
        let response: Reply?
    }

    enum Reply: Decodable {
        case hello, subscribed, status(ConnectionSnapshot), nodes([Destination])

        private enum CodingKeys: String, CodingKey {
            case result, protocol_version, topics, nodes
        }

        init(from decoder: Decoder) throws {
            let values = try decoder.container(keyedBy: CodingKeys.self)
            switch try values.decode(String.self, forKey: .result) {
            case "hello" where try values.decode(UInt32.self, forKey: .protocol_version) == 1:
                self = .hello
            case "subscribed" where try values.decode([String].self, forKey: .topics).contains("state"):
                self = .subscribed
            case "status":
                self = .status(try ConnectionSnapshot(from: decoder))
            case "nodes":
                self = .nodes(try values.decode([Destination].self, forKey: .nodes))
            default:
                throw StatusProtocolError.unexpectedFrame
            }
        }
    }

    struct Event: Decodable {
        let event: String
        let view: ConnectionSnapshot?
    }

    func reply(to request: StatusRequest) throws -> Reply {
        guard kind == "response", id == request.rawValue, outcome?.status == "ok",
              let reply = outcome?.response else { throw StatusProtocolError.unexpectedFrame }
        return reply
    }

    func stateEvent() throws -> ConnectionSnapshot? {
        guard kind == "event", let event else { throw StatusProtocolError.unexpectedFrame }
        guard event.event == "state" else { return nil }
        guard let view = event.view else { throw StatusProtocolError.unexpectedFrame }
        return view
    }
}
