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

    @Test func migrationRequiresIndependentImportCapabilities() async throws {
        let daemon = TestDaemon()
        daemon.supportsRefresh = true
        daemon.supportsNodeImport = true
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        await #expect(throws: DaemonProtocolError.unsupportedOperation) {
            try await daemon.client.importSubscriptionIfMissing("https://example.invalid/feed")
        }
        await #expect(throws: DaemonProtocolError.unsupportedOperation) {
            try await daemon.client.importLegacyPortal("link")
        }
        #expect(daemon.commands.isEmpty)
    }

    @Test func migrationReportsOnlyNewIDsAndPreservesWarnings() async throws {
        let daemon = TestDaemon()
        daemon.subscriptionImport =
            #"{"result":"subscription_added","id":"s1","warning":"Skipped"}"#
        daemon.legacyPortalImport = #"{"result":"nodes_imported","ids":["n1"],"warning":"Skipped"}"#
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let client = daemon.client
        let url = "https://example.invalid/feed"
        let added = try await client.importSubscriptionIfMissing(url)
        #expect(added.id == "s1")
        #expect(added.hasWarning)
        daemon.subscriptionImport = #"{"result":"subscription_already_present"}"#
        let repeated = try await client.importSubscriptionIfMissing(url)
        #expect(repeated.id == nil)
        #expect(repeated.hasWarning == false)
        daemon.subscriptionImport =
            #"{"result":"subscription_already_present","warning":"Skipped"}"#
        let partial = try await client.importSubscriptionIfMissing(url)
        #expect(partial.id == nil && partial.hasWarning)
        let imported = try await client.importLegacyPortal("link")
        #expect(imported.ids == ["n1"])
        #expect(imported.hasWarning)
        daemon.legacyPortalImport = #"{"result":"nodes_imported","ids":[]}"#
        let duplicate = try await client.importLegacyPortal("link")
        #expect(duplicate.ids.isEmpty)
        #expect(duplicate.hasWarning == false)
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

    @Test func providerPreviewAndApprovalKeepTheExactSourceAndRevision() async throws {
        let daemon = TestDaemon()
        daemon.routing = #"""
            {"result":"routing","sources":[
              {"source":{"id":"a","fetched_at_ms":123,"policy":1},"portal":"Oslo","selected":false},
              {"source":{"id":"a","fetched_at_ms":123,"policy":2},"portal":"Warsaw","selected":true},
              {"source":{"id":"b","fetched_at_ms":456,"policy":1},"portal":null,"selected":false}
            ],"local_rules":[{"kind":"exact","target":"example.test","route":"block"}]}
            """#
        daemon.providerRules = #"""
            {"result":"provider_rules","total":10,"rules":[
              {"target":"example.test","kind":"exact","route":"direct"},
              {"target":"other.test","kind":"subdomains","route":"selected_proxy"},
              {"target":"sample","kind":"contains","route":"block"},
              {"target":"category-test","kind":"geosite","route":"direct"},
              {"target":"private","kind":"geoip","route":"block"},
              {"target":"192.0.2.1","kind":"ip","route":"direct"},
              {"target":"2001:db8::/32","kind":"cidr","route":"selected_proxy"},
              {"target":"bittorrent","kind":"protocol","route":"block"}
            ]}
            """#
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let client = daemon.client
        let routing = try await client.getRouting()
        #expect(routing.sources.map(\.portal) == ["Oslo", "Warsaw", nil])
        let source = try #require(routing.sources.first(where: \.selected)?.source)
        #expect(source == RoutingSource(id: "a", fetchedAtMs: 123, policy: 2))
        let rule = LocalRule(kind: .exact, target: "example.test", route: .block)
        #expect(routing.localRules == [rule])
        let page = try await client.listProviderRules(source: source, offset: 2)
        #expect(page.total == 10)
        #expect(
            page.rules == [
                ProviderRule(target: rule.target, kind: .exact, route: .direct),
                ProviderRule(target: "other.test", kind: .subdomains, route: .selectedProxy),
                ProviderRule(target: "sample", kind: .contains, route: .block),
                ProviderRule(target: "category-test", kind: .geosite, route: .direct),
                ProviderRule(target: "private", kind: .geoip, route: .block),
                ProviderRule(target: "192.0.2.1", kind: .ip, route: .direct),
                ProviderRule(target: "2001:db8::/32", kind: .cidr, route: .selectedProxy),
                ProviderRule(target: "bittorrent", kind: .protocol, route: .block),
            ])
        try await client.setRoutingSource(source)
        try await client.setRoutingSource(nil)
        try await client.removeLocalRules([rule])
        try await client.addLocalRule(rule)
        #expect(
            daemon.commands == [
                "set_routing_source", "set_routing_source", "remove_local_rules", "add_local_rule",
            ])
    }

    @Test func localRulesDoNotRequireAProvider() async throws {
        let daemon = TestDaemon()
        daemon.routingCapabilities = ["get_routing"]
        daemon.routing = #"""
            {"result":"routing","sources":[],"local_rules":[
              {"kind":"geoip","target":"private","route":"direct"},
              {"kind":"geosite","target":"example","route":"block"},
              {"kind":"geosite","target":"category-test","route":"selected_proxy"},
              {"kind":"ip","target":"192.0.2.1","route":"block"},
              {"kind":"cidr","target":"2001:db8::/32","route":"direct"}
            ]}
            """#
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let routing = try await daemon.client.getRouting()
        #expect(
            routing.localRules == [
                LocalRule(kind: .geoip, target: "private", route: .direct),
                LocalRule(kind: .geosite, target: "example", route: .block),
                LocalRule(kind: .geosite, target: "category-test", route: .selectedProxy),
                LocalRule(kind: .ip, target: "192.0.2.1", route: .block),
                LocalRule(kind: .cidr, target: "2001:db8::/32", route: .direct),
            ])
    }

    @Test func domainChecksDistinguishProtectedOverridesFromUnknownRoutes() async throws {
        let daemon = TestDaemon()
        daemon.routing = #"{"result":"routing","sources":[],"local_rules":[]}"#
        daemon.domainCheck = #"""
            {"result":"domain_check","decision":{"origin":"local","route":"selected_proxy",
            "matched":"example.test","overrides":"block","protected":true,
            "source":{"id":"sub","fetched_at_ms":20,"policy":2}}}
            """#
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let decision = try await daemon.client.checkDomain("sub.example.test", mode: .tun)
        #expect(decision.origin == .local)
        #expect(decision.route == .selectedProxy)
        #expect(decision.matched == "example.test")
        #expect(decision.overrides == .block)
        #expect(decision.source == RoutingSource(id: "sub", fetchedAtMs: 20, policy: 2))
        #expect(decision.protected)
        daemon.domainCheck = #"""
            {"result":"domain_check","decision":{"origin":"unknown","route":null,
            "matched":null,"overrides":null,"protected":false}}
            """#
        let unknown = try await daemon.client.checkDomain("other.test", mode: .proxy)
        #expect(unknown.origin == .unknown)
        #expect(unknown.route == nil)
        #expect(unknown.protected == false)
        await #expect(throws: DaemonProtocolError.unsupportedOperation) {
            try await daemon.client.checkDomain("example.test", mode: .unknown)
        }
    }

    @Test func routingOperationsRequireTheirOwnCapability() async throws {
        let daemon = TestDaemon()
        daemon.routing = #"{"result":"routing","sources":[],"local_rules":[]}"#
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let client = daemon.client
        let rule = LocalRule(kind: .exact, target: "example.test", route: .direct)
        let source = RoutingSource(id: "a", fetchedAtMs: 123, policy: 1)
        let capabilities = daemon.routingCapabilities
        let actions: [(String, () async throws -> Void)] = [
            ("get_routing", { _ = try await client.getRouting() }),
            ("set_routing_source", { try await client.setRoutingSource(nil) }),
            ("list_provider_rules", { _ = try await client.listProviderRules(source: source) }),
            ("add_local_rule", { try await client.addLocalRule(rule) }),
            ("remove_local_rules", { try await client.removeLocalRules([rule]) }),
            ("check_domain", { _ = try await client.checkDomain("example.test", mode: .tun) }),
        ]
        for (missing, action) in actions {
            daemon.routingCapabilities = capabilities.filter { $0 != missing }
            await #expect(throws: DaemonProtocolError.unsupportedOperation, "Missing \(missing)") {
                try await action()
            }
        }
        #expect(daemon.commands.isEmpty)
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
                #"{"result":"hello","protocol_version":19,"capabilities":["subscriptions"]}"#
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
