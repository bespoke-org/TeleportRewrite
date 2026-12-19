import Foundation
import Network
import Testing

@testable import DaemonClient

@MainActor
struct DaemonClientTests {
    @Test func reconnectsAfterEOF() async throws {
        let daemon = TestDaemon()
        try await daemon.listen { try await replyAndClose($0) }
        let client = daemon.client
        let (updates, publisher) = AsyncStream<DaemonStatus>.makeStream()
        defer { publisher.finish() }

        try await withThrowingTaskGroup(of: Void.self) { group in
            group.addTask { await client.observe { status in publisher.yield(status) } }
            group.addTask {
                var sawConnection = false
                var sawEOF = false
                for await status in updates {
                    switch status {
                    case .reported(let view):
                        #expect(view.stage == .connected)
                        if sawEOF { return }
                        #expect(
                            !sawConnection,
                            "The snapshot’s matching state event should be coalesced")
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
                throw DaemonProtocolError.timeout
            }
            defer { group.cancelAll() }
            _ = try await group.next()
        }
    }

    @Test func probeDeadlineResetsForEachPrivateResult() async throws {
        let daemon = TestDaemon()
        daemon.probeEventInterval = .milliseconds(300)
        let ids = ["a", "b", "c", "d", "oslo"]
        daemon.probeEvents = ids.map {
            #"{"node_id":"\#($0)","ttfb_ms":17}"#
        }
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        try await confirmation("Each result delivered once", expectedCount: ids.count) { received in
            try await daemon.client.probe(ids, idleTimeout: .seconds(1)) { result in
                #expect(ids.contains(result.nodeID))
                #expect(result.milliseconds == 17)
                received()
            }
        }
    }

    @Test func silentProbeQueueTimesOut() async throws {
        let daemon = TestDaemon()
        daemon.probeEvents = []
        try await daemon.start(snapshot: #""stage":"disconnected""#, holdAcknowledgement: true)
        await #expect(throws: DaemonProtocolError.timeout) {
            try await daemon.client.probe(["oslo"], idleTimeout: .milliseconds(100)) { _ in
                Issue.record("Unexpected measurement")
            }
        }
        #expect(daemon.commands == ["probe_nodes"])
    }

    @Test func deletionAndSharingRequireDaemonSupport() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        await #expect(throws: DaemonProtocolError.unsupportedOperation) {
            try await daemon.client.updatePortals(.deleteNode("a"))
        }
        await #expect(throws: DaemonProtocolError.unsupportedOperation) {
            try await daemon.client.shareLink(PortalTarget(.portal, id: "a"))
        }
    }

    @Test func managementSkipsUnsupportedSubscriptions() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        daemon.savedDestination("oslo")
        let list = try await daemon.client.destinationList(forManagement: true)
        #expect(list.capabilities.isEmpty)
        #expect(list.nodes.count == 2)
        #expect(list.subscriptions.isEmpty)
    }

    @Test func listDestinationsUsesASeparateReadOnlyHandshake() async throws {
        let daemon = TestDaemon()
        try await daemon.listen { try await replyAndClose($0, catalogOnly: true) }
        let list = try await daemon.client.destinationList()
        #expect(list.savedNodeID == "b")
        #expect(list.nodes.map(\.id) == ["a", "b"])
        #expect(list.nodes.map(\.name) == ["🇵🇱 Польша", "🇵🇱 Польша"])
        #expect(list.nodes.map { $0.source?.id } == [nil, "sub-1"])
        let subscription = try #require(list.subscriptions.first)
        #expect(subscription.host == "atlas.example")
        #expect(subscription.nodeCount == 3)
        #expect(subscription.updated == Date(timeIntervalSince1970: 1234))
    }

    private func replyAndClose(_ connection: NetworkConnection<TCP>, catalogOnly: Bool = false)
        async throws
    {
        var replies = [
            (
                1, "hello",
                #"{"result":"hello","protocol_version":10,"capabilities":["subscriptions"]}"#
            )
        ]
        if catalogOnly {
            replies.append(
                (
                    4, "list_nodes",
                    #"""
                    {"result":"nodes","nodes":[{"id":"a","name":"🇵🇱 Польша",\#
                    "source":{"kind":"manual"}},{"id":"b","name":"🇵🇱 Польша",\#
                    "source":{"kind":"subscription","id":"sub-1"}}]}
                    """#
                ))
            replies.append((5, "get_settings", #"{"result":"settings","selected_node":"b"}"#))
            replies.append(
                (
                    10, "list_subscriptions",
                    #"""
                    {"result":"subscriptions","subscriptions":[{"id":"sub-1",\#
                    "url":"https://user:token@atlas.example/path?key=secret",\#
                    "node_count":3,"fetched_at_ms":1234000}]}
                    """#
                ))
        } else {
            replies.append(
                (2, "subscribe", #"{"result":"subscribed","topics":["state","notice"]}"#))
            replies.append((3, "status", #"{"result":"status","stage":"connected","mode":"tun"}"#))
        }
        for (index, item) in replies.enumerated() {
            let (id, operation) = try await readTestRequest(connection)
            #expect(id == item.0)
            #expect(operation == item.1)

            var response = wireFrame(
                #"""
                {"kind":"response","id":\#(item.0),\#
                "outcome":{"status":"ok","response":\#(item.2)}}
                """#
            )
            let last = index == replies.count - 1
            if item.1 == "status" {
                response += wireFrame(
                    #"""
                    {"kind":"event","seq":1,"event":{"event":"state",\#
                    "view":{"stage":"connected","mode":"tun"}}}
                    """#
                )
            }
            try await connection.send(response.prefix(2))
            try await connection.send(response.dropFirst(2), endOfStream: last)
        }
    }
}
