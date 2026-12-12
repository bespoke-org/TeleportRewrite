import Testing

@testable import DaemonClient
@testable import TeleportMenuBar

@MainActor
struct DestinationGroupsTests {
    @Test func separatesStandaloneAndPreservesOrderWithinEachSubscription() {
        let list = DestinationList(
            nodes: [
                Destination(id: "a", name: "Home", source: .init(id: nil)),
                Destination(id: "b", name: "West", source: .init(id: "sub-1")),
                Destination(id: "c", name: "West", source: .init(id: "sub-2")),
                Destination(id: "d", name: "Work"),
                Destination(id: "e", name: "East", source: .init(id: "sub-1")),
            ],
            subscriptionHosts: ["sub-1": "north.example", "sub-2": "atlas.example"])
        let groups = DestinationGroups(list)
        #expect(groups.standalone.map(\.id) == ["a", "d"])
        #expect(groups.subscriptions.map(\.name) == ["atlas.example", "north.example"])
        #expect(groups.subscriptions.map { $0.nodes.map(\.id) } == [["c"], ["b", "e"]])
    }

    @Test func subscriptionsOnOneHostRemainDistinctAndMissingNamesHaveFallbacks() {
        let ids = ["sub-1", "sub-2", "sub-3", "local"]
        let list = DestinationList(
            nodes: ids.map { Destination(id: $0, name: "Relay", source: .init(id: $0)) },
            subscriptionHosts: ["sub-1": "atlas.example", "sub-2": "atlas.example"])
        let groups = DestinationGroups(list)
        #expect(groups.standalone.isEmpty)
        let names = Dictionary(uniqueKeysWithValues: groups.subscriptions.map { ($0.id, $0.name) })
        #expect(names["sub-1"] == "atlas.example · sub-1")
        #expect(names["sub-2"] == "atlas.example · sub-2")
        #expect(names["sub-3"] == "Subscription 3")
        #expect(names["local"] == "Local File")
    }

    @Test func protocolsDistinguishMatchingNamesAndEndpoints() {
        let a = Destination(id: "a", name: "Home", protocol: "vless", endpoint: "relay.example:443")
        let b = Destination(
            id: "b", name: "Home", protocol: "trojan", endpoint: "relay.example:443")
        #expect(a.detailedName != b.detailedName)
    }
}
