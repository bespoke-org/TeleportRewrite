import Foundation
import Testing

@testable import DaemonClient
@testable import TeleportMenuBar

@MainActor
struct DestinationGroupsTests {
    @Test func addFirstPortalRequiresAnEmptyCatalogAndAnAvailableImportAction() {
        var list = DestinationList(nodes: [], capabilities: [.nodeImport])
        #expect(DestinationCatalog.loaded(list).canAddFirstPortal)
        #expect(!DestinationCatalog.loading(list).canAddFirstPortal)
        #expect(!DestinationCatalog.failed(list).canAddFirstPortal)
        list.capabilities = [.subscriptions, .subscriptionFetch]
        #expect(DestinationCatalog.loaded(list).canAddFirstPortal)
        for capabilities: Set<PortalCapability> in [[], [.subscriptions], [.subscriptionFetch]] {
            list.capabilities = capabilities
            #expect(!DestinationCatalog.loaded(list).canAddFirstPortal)
        }
        let populated = DestinationList(
            nodes: [Destination(id: "a", name: "Home")], capabilities: [.nodeImport])
        #expect(!DestinationCatalog.loaded(populated).canAddFirstPortal)
    }

    @Test func providerUsageSummary() throws {
        func usage(_ json: String) throws -> SubscriptionUsage {
            try JSONDecoder().decode(SubscriptionUsage.self, from: Data(json.utf8))
        }
        let bytes = Int64(1_073_741_824).formatted(.byteCount(style: .binary))
        let quota = Int64(4_294_967_296).formatted(.byteCount(style: .binary))
        let capped = try usage(#"{"used_bytes":1073741824,"total_bytes":4294967296}"#)
        #expect(capped.trafficSummary == "\(bytes) of \(quota)")
        #expect(capped.fractionUsed == 0.25)
        #expect(capped.expiresAt == nil)
        #expect(try usage(#"{"used_bytes":8,"total_bytes":4}"#).fractionUsed == 1)
        let unlimited = try usage(#"{"used_bytes":1073741824,"total_bytes":0}"#)
        #expect(unlimited.trafficSummary == "\(bytes) of Unlimited")
        #expect(unlimited.fractionUsed == nil)
        #expect(
            try usage(#"{"used_bytes":1073741824}"#).trafficSummary == "\(bytes) of Unknown")
        let expiry = try usage(#"{"expires_at_ms":1800000000000}"#)
        let deadline = Date(timeIntervalSince1970: 1_800_000_000)
        #expect(expiry.trafficSummary == nil)
        #expect(expiry.expiresAt == deadline)
        let quotaOnly = try usage(#"{"total_bytes":4294967296}"#)
        #expect(quotaOnly.trafficSummary == "Unknown of \(quota)")
        #expect(quotaOnly.fractionUsed == nil)
    }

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
                    announcement: nil, usage: nil),
                .init(
                    id: "sub-2", host: "atlas.example", nodeCount: 1, updated: nil,
                    announcement: nil, usage: nil),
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
                    announcement: nil, usage: nil),
                .init(
                    id: "sub-2", host: "atlas.example", nodeCount: 1, updated: nil,
                    announcement: nil, usage: nil),
                .init(
                    id: "sub-4", host: nil, nodeCount: 1, updated: nil, announcement: nil,
                    usage: nil),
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
            id: "sub-1", host: "example.com", nodeCount: 2, updated: nil, announcement: nil,
            usage: nil)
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

    @Test func subscriptionDetailsRequireAnUnambiguousID() {
        let first = PortalSubscription(
            id: "shared", host: "example.invalid", nodeCount: 1, updated: nil,
            announcement: nil, usage: nil, accountURL: URL(string: "https://example.invalid/a"))
        var list = DestinationList(nodes: [], subscriptions: [first])
        #expect(list.uniqueSubscription(id: "shared") == first)
        #expect(list.uniqueSubscription(id: "missing") == nil)
        var second = first
        second.accountURL = URL(string: "https://example.invalid/b")
        list.subscriptions.append(second)
        #expect(list.uniqueSubscription(id: "shared") == nil)
    }

    @Test func providerTitlesFollowRefreshUntilOverridden() throws {
        let suite = "PortalNamesTests.\(UUID())"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = PortalStore(client: nil, defaults: defaults)
        var source = try JSONDecoder().decode(
            PortalSubscription.self,
            from: Data(
                #"{"id":"a","url":"https://north.example/feed","node_count":1,"profile_title":"North"}"#
                    .utf8))
        func group() throws -> DestinationGroups.Subscription {
            let list = DestinationList(
                nodes: [Destination(id: "1", name: "Relay", source: .subscription(source.id))],
                subscriptions: [source])
            return try #require(DestinationGroups(list, names: store.names).subscriptions.first)
        }
        #expect(try group().name == "North")
        store.rename(source.nameKey, to: "Work")
        source.profileTitle = "South"
        #expect(try group().name == "Work")
        store.rename(source.nameKey, to: "")
        #expect(try group().name == "South")
        #expect(try group().nodes.first?.name == "Relay")
        source.profileTitle = nil
        #expect(try group().name == "north.example")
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

    @Test func favouritesPersistInAddedOrderAndResolveOnlyCurrentDestinations() throws {
        let suite = "FavouriteTests.\(UUID())"
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let store = PortalStore(client: nil, defaults: defaults)
        let home = Destination(id: "home", name: "Original")
        let west = Destination(id: "west", name: "West", source: .subscription("s"))
        store.rename(home.nameKey, to: "Work")
        store.rename(west.nameKey, to: "Old standalone name")
        for id in ["west", "gone", "home"] { store.toggleFavourite(id) }
        let restored = PortalStore(client: nil, defaults: defaults)
        let list = DestinationList(nodes: [home, west], savedNodeID: west.id)
        let groups = DestinationGroups(
            list, names: restored.names, favouriteIDs: restored.favouriteIDs)
        #expect(groups.favourites.map(\.name) == ["West", "Work"])
        #expect(DestinationGroups(list, favouriteIDs: ["west", "west"]).favourites == [west])
        #expect(groups.standalone.map(\.id) == ["home"])
        #expect(groups.subscriptions.first?.nodes == [west])
        restored.toggleFavourite(west.id)
        let fresh = PortalStore(client: nil, defaults: defaults)
        #expect(fresh.favouriteIDs == ["gone", "home"])
        #expect(list.validSavedNodeID == west.id)
        #expect(DestinationGroups(list, favouriteIDs: ["gone"]).favourites.isEmpty)
    }

    @Test(arguments: [
        "relay.example:443", "localhost:1", "relay.example.:8443", "192.0.2.1:65535",
        "[2001:db8::1]:443", "пример.example:443", "xn--e1afmkfd.example:443",
    ])
    func copyAddressPreservesServerEndpoints(_ address: String) {
        let node = Destination(id: "n", name: "Oslo", protocol: "vless", endpoint: address)
        #expect(node.copyableAddress == address)
    }

    @Test(arguments: [
        "", "relay.example", ":443", "relay.example:0", "relay.example:65536",
        "relay.example:443/path", "relay.example/path:443", "user@relay.example:443",
        "one.example\ntwo.example:443", "one.example\u{0}two.example:443", "bad host:443",
        "relay.example:443?x", "relay.example:443#x", "one%0Atwo.example:443",
        "bad..example:443", "-bad.example:443", "999.0.2.1:443", "[bad]:443", "2001:db8::1:443",
    ])
    func copyAddressRejectsMalformedEndpoints(_ address: String) {
        let node = Destination(id: "n", name: "Oslo", protocol: "vless", endpoint: address)
        #expect(node.copyableAddress == nil)
    }

    @Test func copyAddressRequiresASingleEndpoint() {
        #expect(Destination(id: "n", name: "Oslo").copyableAddress == nil)
        let group = Destination(
            id: "b", name: "Group", protocol: "balancer", endpoint: "relay.example:443")
        #expect(group.copyableAddress == nil)
    }

    @Test func protocolsDistinguishMatchingNamesAndEndpoints() {
        let a = Destination(id: "a", name: "Home", protocol: "vless", endpoint: "relay.example:443")
        let b = Destination(
            id: "b", name: "Home", protocol: "trojan", endpoint: "relay.example:443")
        #expect(a.detailedName != b.detailedName)
    }
}
