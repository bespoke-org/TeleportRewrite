import DaemonClient
import Foundation
import Testing

@testable import TeleportMenuBar

struct DaemonIntegrationTests {
    // The Rust daemon reads only the fixture in this directory. No system service or TUN is
    // involved.
    @Test(
        .enabled(
            if: ProcessInfo.processInfo.environment["TP_TEST_DAEMON"] != nil,
            "Run just test-integration"),
        .timeLimit(.minutes(1)))
    @MainActor
    func savesDestinationThroughRustDaemon() async throws {
        let directory = URL(
            filePath: "/tmp/tp-ipc-\(UUID().uuidString)", directoryHint: .isDirectory)
        let socket = directory.appending(path: "daemon.sock").path
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: false,
            attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: directory) }

        let fixture =
            "vless://11111111-1111-1111-1111-111111111111@127.0.0.1:443?encryption=none#Local"
        try ("#announce: Maintenance tonight\n" + fixture).write(
            to: directory.appending(path: "subscription.txt"), atomically: true, encoding: .utf8)

        let subscriptionURL = "https://provider.example/sub?token=test-only%2B1"
        try #"[{"id":"remote","url":"\#(subscriptionURL)"}]"#.write(
            to: directory.appending(path: "subscriptions.json"), atomically: true, encoding: .utf8)

        let daemon = Process()
        let binary = try #require(ProcessInfo.processInfo.environment["TP_TEST_DAEMON"])
        daemon.executableURL = URL(filePath: binary)
        daemon.arguments = [
            "--xray", directory.appending(path: "missing-xray").path,
            "--socket", socket, "--state-dir", directory.path, "--probe-url", "http://127.0.0.1:1/",
        ]
        try daemon.run()
        defer {
            if daemon.isRunning { daemon.terminate() }
            daemon.waitUntilExit()
        }

        // Subscribe before reading the snapshot, just as the menu bar does on launch.
        let client = DaemonClient(path: socket, clientVersion: "integration-test")
        let (updates, output) = AsyncStream<DaemonStatus>.makeStream()
        let observation = Task { await client.observe { output.yield($0) } }
        defer { observation.cancel() }

        let status = try #require(await updates.first(where: { @Sendable in $0.isAvailable }))
        #expect(status.stage == .disconnected)

        let version = try #require(ProcessInfo.processInfo.environment["TP_TEST_VERSION"])
        let matching = DaemonClient(path: socket, clientVersion: version)
        let expected = URL(filePath: binary)
        let fresh = try await matching.updateStatus(daemon: expected)
        #expect(fresh.stage == .disconnected)
        await #expect(throws: Error.self) { try await client.updateStatus(daemon: expected) }
        // Standalone diagnostics must never report the system helper as ready.
        await #expect(throws: Error.self) {
            try await matching.updateStatus(daemon: expected, requireHelper: true)
        }
        await #expect(throws: Error.self) { try await matching.updateStatus(daemon: directory) }

        let list = try await client.destinationList()
        #expect(list.savedNodeID == nil)
        #expect(list.capabilities.contains(.killSwitch))
        try await client.setKillSwitch(true)
        let enabled = try #require(
            await updates.first(where: { @Sendable in $0.snapshot?.killSwitch == .enabled }))
        #expect(enabled.stage == .disconnected)
        try await checkRoutingWithKillSwitchEnabled(client)
        try await checkLocalRulesWithoutGeoData(client)
        try await client.setKillSwitch(false)
        let disabled = try #require(
            await updates.first(where: { @Sendable in
                $0.isAvailable && $0.snapshot?.killSwitch == nil
            }))
        #expect(disabled.stage == .disconnected)
        #expect(list.capabilities.contains(.probeCache))
        #expect(list.capabilities.contains(.probe))
        // Unknown IDs exercise the probe event stream without starting Xray or touching the network.
        try await client.probe(["missing"]) { result in
            #expect(result.nodeID == "missing")
            #expect(!result.isMeasurement)
        }
        #expect(list.probes.isEmpty)
        #expect(list.nodes.map(\.name) == ["Local"])
        let node = try #require(list.nodes.first)
        #expect(node.source?.id == "local")
        #expect(node.protocol == "vless")
        #expect(node.endpoint == "127.0.0.1:443")
        try await client.submit(.save(node.id))
        #expect(try await client.destinationList().savedNodeID == node.id)

        #expect(list.capabilities.contains(.portalSharing))
        let providerLink = try await client.shareLink(PortalTarget(.subscription, id: "remote"))
        #expect(providerLink == subscriptionURL)
        await #expect(throws: DaemonFailure.self) {
            try await client.shareLink(PortalTarget(.subscription, id: "local"))
        }
        let target = PortalTarget(.portal, id: node.id)
        await #expect(throws: DaemonFailure.self) {
            try await client.shareLink(target)
        }

        // A shared portal appears once in the picker, but the standalone copy can be deleted.
        let separateCredentials = fixture.replacingOccurrences(of: "11111111", with: "22222222")
            .replacingOccurrences(of: "#Local", with: "#%4Cocal")
        let imported = try await client.updatePortals(.importNode(separateCredentials))
        let exported = try await client.shareLink(target)
        #expect(exported == separateCredentials)
        #expect(imported == .nodesImported([node.id]))
        let duplicate = try await client.updatePortals(.importNode(exported))
        #expect(duplicate == .nodesImported([]))
        #expect(try await client.destinationList().nodes == [node])
        let shared = try await client.destinationList(forManagement: true)
        #expect(shared.standalone.map(\.id) == [node.id])
        #expect(shared.standalone.first?.shareable == true)
        try await client.updatePortals(.deleteNode(node.id))
        await #expect(throws: DaemonFailure.self) {
            try await client.shareLink(target)
        }
        let reimported = try await client.updatePortals(.importNode(exported))
        #expect(reimported == .nodesImported([node.id]))
        #expect(try await client.shareLink(target) == separateCredentials)
        try await client.updatePortals(.deleteNode(node.id))
        let remaining = try await client.destinationList()
        #expect(remaining.nodes == [node])
        #expect(remaining.savedNodeID == node.id)

        let suite = "PortalDeletionTests.\(UUID())"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = PortalStore(client: client, defaults: defaults)
        let link = "trojan://fake@manual.example:443#Manual"
        let config = """
            {"outbounds":[{"protocol":"trojan","tag":"Manual",
              "settings":{"servers":[{"address":"manual.example","port":443,"password":"fake","level":0}]},
              "streamSettings":{"network":"tcp","security":"none"}}]}
            """
        await store.update(.importNode(config), name: "Custom")
        let unlinked = try #require(store.list?.standalone.first)
        #expect(unlinked.shareable != true)
        let manualTarget = PortalTarget(.portal, id: unlinked.id)
        await #expect(throws: DaemonFailure.self) { try await client.shareLink(manualTarget) }
        let managed = try #require(store.list)
        #expect(managed.capabilities.contains(.portalDeletion))
        let local = try #require(managed.subscriptions.first { $0.id == "local" })
        #expect(local.nodeCount == 1)
        #expect(local.announcement == "Maintenance tonight")
        #expect(managed.nodes.filter { $0.source?.id == nil }.map(\.name) == ["Manual"])
        #expect(managed.savedNodeID == node.id)
        await #expect(throws: DaemonFailure.self) {
            try await client.updatePortals(.refreshSubscription("local"))
        }
        await #expect(throws: DaemonFailure.self) {
            try await client.updatePortals(.deleteSubscription("local"))
        }
        #expect(
            FileManager.default.fileExists(
                atPath: directory.appending(path: "subscription.txt").path))

        let manual = try #require(managed.standalone.first)
        try await client.submit(.save(manual.id))
        #expect(store.names[manual.nameKey] == "Custom")
        // Another client adds a different portal between the last read and our duplicate import.
        try await client.updatePortals(.importNode("trojan://fake@other.example:443#Other"))
        await store.update(.importNode(link), name: "Wrong")
        #expect(store.notice != nil)
        #expect(store.names == [manual.nameKey: "Custom"])
        store.notice = nil
        let other = try #require(store.list?.standalone.first { $0.name == "Other" })
        await store.update(.deleteNode(other.id))
        await store.update(.deleteNode(manual.id))
        #expect(store.notice == nil)
        #expect(store.names[manual.nameKey] == nil)
        #expect(store.list?.standalone == [])
        #expect(try await client.destinationList().nodes == [node])
        #expect(store.list?.savedNodeID == nil)
        await #expect(throws: DaemonFailure.self) {
            try await client.updatePortals(.deleteNode(manual.id))
        }

        let second = "trojan://fake@second.example:443#Second"
        let batch = [link, second, link].joined(separator: "\n")
        await store.update(.importNode(batch), name: "Ambiguous")
        #expect(store.names.isEmpty)
        #expect(store.notice != nil)
        #expect(store.list?.standalone.map(\.name) == ["Manual", "Second"])
        let secondID = try #require(store.list?.standalone.last?.id)
        try await client.updatePortals(.deleteNode(secondID))
        store.notice = nil
        await store.update(.importNode(batch), name: "Only new node")
        #expect(store.names == [Destination.nameKey(secondID): "Only new node"])
        #expect(store.notice == nil)

        let pasted = "trojan://fake@setup.example:443?tls=1#Setup"
        #expect(await store.addFromSetup("  \(pasted)\n") == .success(warning: nil))
        #expect(await store.addFromSetup(pasted) == .success(warning: nil))
        #expect(store.list?.standalone.map(\.name) == ["Manual", "Second", "Setup"])
        #expect(store.list?.savedNodeID == nil)
        #expect(store.names == [Destination.nameKey(secondID): "Only new node"])
    }

    private func checkLocalRulesWithoutGeoData(_ client: DaemonClient) async throws {
        for kind in [LocalKind.geosite, .geoip] {
            await #expect(throws: DaemonFailure.self) {
                try await client.addLocalRule(
                    LocalRule(kind: kind, target: "missing", route: .block))
            }
        }
        let rules = [
            LocalRule(kind: .ip, target: "2001:db8::1", route: .block),
            LocalRule(kind: .cidr, target: "192.0.2.0/24", route: .selectedProxy),
        ]
        for rule in rules { try await client.addLocalRule(rule) }
        #expect(try await client.getRouting().localRules == rules)
        let stale = LocalRule(kind: .cidr, target: rules[1].target, route: .block)
        let error = await #expect(throws: DaemonFailure.self) {
            try await client.removeLocalRules([rules[0], stale])
        }
        #expect(error?.code == .notFound)
        #expect(try await client.getRouting().localRules == rules)
        try await client.removeLocalRules(rules)
        #expect(try await client.getRouting().localRules.isEmpty)
    }

    private func checkRoutingWithKillSwitchEnabled(_ client: DaemonClient) async throws {
        let direct = LocalRule(kind: .subdomains, target: "example.test", route: .direct)
        try await client.addLocalRule(direct)
        try await client.setRoutingSource(nil)
        #expect(try await client.getRouting().localRules == [direct])

        let vpn = try await client.checkDomain("sub.example.test", mode: .tun)
        #expect(vpn.origin == .local)
        #expect(vpn.route == .selectedProxy)
        #expect(vpn.protected)
        #expect(vpn.matched == direct.target)
        let proxy = try await client.checkDomain("sub.example.test", mode: .proxy)
        #expect(proxy.route == .direct)
        #expect(proxy.protected == false)

        let other = LocalRule(kind: .subdomains, target: direct.target, route: .block)
        let duplicate = await #expect(throws: DaemonFailure.self) {
            try await client.addLocalRule(other)
        }
        #expect(duplicate?.code == .conflict)
        let invalid = await #expect(throws: DaemonFailure.self) {
            try await client.addLocalRule(
                LocalRule(kind: .subdomains, target: "https://example.test", route: .block))
        }
        #expect(invalid?.code == .invalidRequest)
        let stale = await #expect(throws: DaemonFailure.self) {
            try await client.removeLocalRules([other])
        }
        #expect(stale?.code == .notFound)
        try await client.removeLocalRules([direct])
        #expect(try await client.checkDomain(direct.target, mode: .tun).origin == .default)
    }
}
