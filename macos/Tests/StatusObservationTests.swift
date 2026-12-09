import Foundation
import Network
import Testing
@testable import DaemonClient

struct StatusObservationTests {
    @Test func reconnectsAfterEOF() async throws {
        let path = "/tmp/teleport-status-\(UUID().uuidString).sock"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let listener = try NetworkListener(using: .parameters { TCP() }.localEndpoint(.unix(path: path)))
        let client = DaemonStatusClient(path: path, clientVersion: "test")
        let (updates, publisher) = AsyncStream<DaemonStatus>.makeStream()
        defer { publisher.finish() }

        try await withThrowingTaskGroup(of: Void.self) { group in
            group.addTask { try await listener.run { try await replyAndClose($0) } }
            group.addTask { await client.observe { status in publisher.yield(status) } }
            group.addTask {
                var sawConnection = false
                var sawEOF = false
                for await status in updates {
                    switch status {
                    case .reported(let view):
                        #expect(view.stage == .connected)
                        if sawEOF { return }
                        #expect(!sawConnection, "The snapshot’s matching state event should be coalesced")
                        sawConnection = true
                    case .unavailable where sawConnection:
                        sawEOF = true
                    default:
                        break
                    }
                }
            }
            group.addTask {
                try await Task.sleep(for: .seconds(8))
                throw StatusProtocolError.handshakeTimeout
            }
            defer { group.cancelAll() }
            _ = try await group.next()
        }
    }

    @Test func listDestinationsUsesASeparateReadOnlyHandshake() async throws {
        let path = "/tmp/teleport-nodes-\(UUID().uuidString).sock"
        defer { try? FileManager.default.removeItem(atPath: path) }
        let (ready, signal) = AsyncStream<Void>.makeStream()
        defer { signal.finish() }
        let listener = try NetworkListener(using: .parameters { TCP() }.localEndpoint(.unix(path: path)))
            .onStateUpdate { _, state in
                if case .ready = state { signal.yield(()) }
            }
        try await withThrowingTaskGroup(of: Void.self) { group in
            group.addTask { try await listener.run { try await replyAndClose($0, catalogOnly: true) } }
            group.addTask {
                for await _ in ready {
                    let nodes = try await DaemonStatusClient(path: path, clientVersion: "test").listDestinations()
                    #expect(nodes.map(\.id) == ["a", "b"])
                    #expect(nodes.map(\.name) == ["🇵🇱 Польша", "🇵🇱 Польша"])
                    return
                }
            }
            group.addTask {
                try await Task.sleep(for: .seconds(8))
                throw StatusProtocolError.handshakeTimeout
            }
            defer { group.cancelAll() }
            _ = try await group.next()
        }
    }

    private func replyAndClose(_ connection: NetworkConnection<TCP>, catalogOnly: Bool = false) async throws {
        var replies = [(1, "hello", #"{"result":"hello","protocol_version":1}"#)]
        if catalogOnly {
            replies.append((4, "list_nodes", #"{"result":"nodes","nodes":[{"id":"a","name":"🇵🇱 Польша","protocol":"vless"},{"id":"b","name":"🇵🇱 Польша"}]}"#))
        } else {
            replies.append((2, "subscribe", #"{"result":"subscribed","topics":["state"]}"#))
            replies.append((3, "status", #"{"result":"status","stage":"connected"}"#))
        }
        for (index, item) in replies.enumerated() {
            let prefix = try await connection.receive(exactly: 4).content
            let length = try StatusProtocol.payloadLength(prefix)
            let data = try await connection.receive(exactly: length).content
            let request = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
            #expect(request["id"] as? Int == item.0)
            #expect((request["request"] as? [String: Any])?["op"] as? String == item.1)

            var response = wireFrame(#"{"kind":"response","id":\#(item.0),"outcome":{"status":"ok","response":\#(item.2)}}"#)
            let last = index == replies.count - 1
            if item.1 == "status" {
                response += wireFrame(#"{"kind":"event","seq":1,"event":{"event":"state","view":{"stage":"connected"}}}"#)
            }
            try await connection.send(response.prefix(2))
            try await connection.send(response.dropFirst(2), endOfStream: last)
        }
    }

    private func wireFrame(_ json: String) -> Data {
        let data = Data(json.utf8)
        var prefix = UInt32(data.count).bigEndian
        return withUnsafeBytes(of: &prefix) { Data($0) } + data
    }
}
