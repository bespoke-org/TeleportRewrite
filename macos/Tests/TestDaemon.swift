import Foundation
import Network
import Testing

@testable import DaemonClient

/// Each test owns one temporary Unix socket and controls the daemon's events and settings replies.
@MainActor
final class TestDaemon {
    private let path = "/tmp/tp-test-\(UUID().uuidString).sock"
    var client: DaemonClient { .init(path: path, clientVersion: "test") }
    private let events = AsyncStream<String>.makeStream()
    private let settings = AsyncStream<String>.makeStream()
    private let acknowledgements = AsyncStream<Void>.makeStream()
    private var server: Task<Void, Never>?
    private(set) var commands: [String] = []

    func listen(_ respond: @escaping @Sendable (NetworkConnection<TCP>) async throws -> Void)
        async throws
    {
        let (ready, signal) = AsyncThrowingStream<Void, Error>.makeStream()
        let listener = try NetworkListener(
            using: .parameters { TCP() }.localEndpoint(.unix(path: path))
        )
        .onStateUpdate { _, state in
            if case .ready = state { signal.finish() }
        }
        server = Task {
            do { try await listener.run(respond) } catch { signal.finish(throwing: error) }
        }
        for try await _ in ready {}
    }

    func start(snapshot: String, reject: Bool = false, holdAcknowledgement: Bool = false)
        async throws
    {
        try await listen { [weak self, events, settings, acknowledgements] connection in
            func reply(_ id: Int, outcome: String) async throws {
                try await connection.send(
                    wireFrame(#"{"kind":"response","id":\#(id),"outcome":\#(outcome)}"#))
            }
            while true {
                let (id, op) = try await readTestRequest(connection)
                let payload: String
                switch op {
                case "hello": payload = #"{"result":"hello","protocol_version":1}"#
                case "subscribe": payload = #"{"result":"subscribed","topics":["state","notice"]}"#
                case "status": payload = #"{"result":"status",\#(snapshot)}"#
                case "list_nodes":
                    payload =
                        #"""
                        {"result":"nodes","nodes":[{"id":"oslo",\#
                        "name":"Oslo"},{"id":"warsaw","name":"Warsaw"}]}
                        """#
                case "get_settings":
                    var iterator = settings.stream.makeAsyncIterator()
                    if let outcome = await iterator.next() { try await reply(id, outcome: outcome) }
                    return
                case "patch_settings": payload = #"{"result":"ok"}"#
                case "disconnect", "connect", "switch_node":
                    await self?.record(op)
                    if reject {
                        try await reply(
                            id,
                            outcome:
                                #"""
                                {"status":"error","error":{"code":"conflict",\#
                                "message":"session_gate is busy"}}
                                """#
                        )
                        return
                    }
                    if holdAcknowledgement {
                        var iterator = acknowledgements.stream.makeAsyncIterator()
                        guard await iterator.next() != nil else { return }
                    }
                    payload = #"{"result":"accepted"}"#
                default:
                    Issue.record("Unexpected request: \(op)")
                    return
                }
                try await reply(id, outcome: #"{"status":"ok","response":\#(payload)}"#)
                switch op {
                case "status":
                    var sequence = 0
                    for await event in events.stream {
                        sequence += 1
                        try await connection.send(
                            wireFrame(#"{"kind":"event","seq":\#(sequence),"event":\#(event)}"#))
                    }
                    return
                case "hello", "subscribe", "list_nodes": continue
                default: return
                }
            }
        }
    }

    func emit(_ event: String) { events.continuation.yield(event) }
    func acknowledge() { acknowledgements.continuation.yield(()) }
    func replyToSettings(_ outcome: String) { settings.continuation.yield(outcome) }
    func savedDestination(_ id: String) {
        replyToSettings(
            #"{"status":"ok","response":{"result":"settings","selected_node":"\#(id)"}}"#)
    }

    private func record(_ command: String) { commands.append(command) }

    isolated deinit {
        events.continuation.finish()
        settings.continuation.finish()
        acknowledgements.continuation.finish()
        server?.cancel()
        try? FileManager.default.removeItem(atPath: path)
    }
}

func readTestRequest(_ connection: NetworkConnection<TCP>) async throws -> (Int, String) {
    let prefix = try await connection.receive(exactly: 4).content
    let length = try DaemonProtocol.payloadLength(prefix)
    let data = try await connection.receive(exactly: length).content
    let frame = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
    let id = try #require(frame["id"] as? Int)
    let operation = try #require((frame["request"] as? [String: Any])?["op"] as? String)
    return (id, operation)
}

func wireFrame(_ json: String) -> Data {
    let data = Data(json.utf8)
    var prefix = UInt32(data.count).bigEndian
    return withUnsafeBytes(of: &prefix) { Data($0) } + data
}
