import Foundation
import Testing

@testable import DaemonClient
@testable import TeleportMenuBar

@MainActor
struct DestinationGroupsTests {
    @Test func separatesStandaloneAndPreservesOrderWithinEachSubscription() {
        let list = DestinationList(
            nodes: [
                Destination(id: "a", name: "Home", source: .manual),
                Destination(id: "b", name: "West", source: .subscription("sub-1")),
                Destination(id: "c", name: "West", source: .subscription("sub-2")),
                Destination(id: "d", name: "Work"),
                Destination(id: "e", name: "East", source: .subscription("sub-1")),
            ],
            subscriptions: [
                .init(
                    id: "sub-1", host: "north.example", nodeCount: 2, updated: nil,
                    announcement: nil),
                .init(
                    id: "sub-2", host: "atlas.example", nodeCount: 1, updated: nil,
                    announcement: nil),
            ])
        let groups = DestinationGroups(list)
        #expect(groups.standalone.map(\.id) == ["a", "d"])
        #expect(groups.subscriptions.map(\.name) == ["atlas.example", "north.example"])
        #expect(groups.subscriptions.map { $0.nodes.map(\.id) } == [["c"], ["b", "e"]])
    }

    @Test func subscriptionsCanShareANameWithoutExposingTheirIDs() {
        let ids = ["sub-1", "sub-2", "sub-3", "sub-4", "local"]
        let list = DestinationList(
            nodes: ids.map { Destination(id: $0, name: "Relay", source: .subscription($0)) },
            subscriptions: [
                .init(
                    id: "sub-1", host: "atlas.example", nodeCount: 1, updated: nil,
                    announcement: nil),
                .init(
                    id: "sub-2", host: "atlas.example", nodeCount: 1, updated: nil,
                    announcement: nil),
                .init(id: "sub-4", host: nil, nodeCount: 1, updated: nil, announcement: nil),
            ])
        let groups = DestinationGroups(list)
        #expect(groups.standalone.isEmpty)
        let names = Dictionary(uniqueKeysWithValues: groups.subscriptions.map { ($0.id, $0.name) })
        #expect(names["sub-1"] == "atlas.example")
        #expect(names["sub-2"] == "atlas.example")
        #expect(names["sub-3"] == "Subscription")
        #expect(names["sub-4"] == "Subscription")
        #expect(names["local"] == "Local File")
    }

    @Test func displayNamesPersistAndLeaveSelectionAndProviderNodesAlone() throws {
        let suite = "PortalNamesTests.\(UUID())"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = PortalStore(client: nil, defaults: defaults)
        let manual = Destination(id: "a", name: "Original")
        let source = PortalSubscription(
            id: "sub-1", host: "example.com", nodeCount: 2, updated: nil, announcement: nil)
        let list = DestinationList(
            nodes: [manual, Destination(id: "b", name: "Relay", source: .subscription(source.id))],
            savedNodeID: manual.id, subscriptions: [source])
        store.rename(manual.nameKey, to: " Work ")
        store.rename(source.nameKey, to: "Personal")
        let restored = PortalStore(client: nil, defaults: defaults)
        let groups = DestinationGroups(list, names: restored.names)
        #expect(groups.standalone.first?.name == "Work")
        #expect(groups.standalone.first?.id == list.validSavedNodeID)
        #expect(groups.subscriptions.first?.name == "Personal")
        #expect(groups.subscriptions.first?.nodes.first?.name == "Relay")
        restored.rename(manual.nameKey, to: " ")
        #expect(manual.displayName(restored.names) == "Original")
    }

    @Test func failedReloadKeepsPortalRowsAvailable() async throws {
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let store = PortalStore(client: daemon.client)
        daemon.savedDestination("oslo")
        await store.load()
        let previous = try #require(store.list)
        daemon.replyToSettings(#"{"status":"error","error":{"code":"io","message":"private"}}"#)
        await store.load()
        #expect(store.list == previous)
        #expect(store.notice != nil)
        #expect(store.notice?.contains("private") == false)
    }

    @Test func protocolsDistinguishMatchingNamesAndEndpoints() {
        let a = Destination(id: "a", name: "Home", protocol: "vless", endpoint: "relay.example:443")
        let b = Destination(
            id: "b", name: "Home", protocol: "trojan", endpoint: "relay.example:443")
        #expect(a.detailedName != b.detailedName)
    }
}
