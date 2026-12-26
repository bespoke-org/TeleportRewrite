import SwiftUI
import Testing

@testable import DaemonClient
@testable import TeleportMenuBar

@MainActor
struct RoutingSettingsTests {
    private let source = RoutingSource(id: "sub", fetchedAtMs: 42, policy: 1)
    private let local = LocalRule(kind: .subdomains, target: "cdn.test", route: .block)
    private let direct = ProviderRule(target: "cdn.test", kind: .subdomains, route: .direct)
    private let off =
        #"{"result":"routing","sources":[{"source":{"id":"sub","fetched_at_ms":42,"policy":1},"portal":null,"selected":false}],"local_rules":[]}"#

    private let notApplied =
        #"{"code":"datapath_unavailable","message":"private","detail":{"reason":"routing_not_applied"}}"#
    private let busy =
        #"{"code":"conflict","message":"private","detail":{"reason":"routing_busy"}}"#

    @Test func savedRuleClosesEditorWithWarningAndReadsBackWithoutRetrying() async throws {
        let daemon = TestDaemon()
        let saved = off.replacingOccurrences(
            of: "[]", with: #"[{"kind":"subdomains","target":"cdn.test","route":"block"}]"#)
        daemon.routing = saved.replacingOccurrences(
            of: #""local_rules":"#, with: #""unconfirmed":true,"local_rules":"#)
        daemon.errors["add_local_rule"] = notApplied
        try await daemon.start(snapshot: #""stage":"connected","mode":"tun""#)
        let store = RoutingStore(client: daemon.client)
        #expect(await store.update(.add(local)))
        #expect(store.snapshot?.localRules == [local])
        #expect(daemon.commands == ["add_local_rule"])
        let notice = try #require(store.notice)
        #expect(notice.contains("saved") && notice.contains("Reconnect"))
        #expect(!notice.contains("private"))
        store.notice = nil
        await store.load()
        #expect(store.snapshot?.unconfirmed == true)
        daemon.routing = saved
        await store.load()
        let reapplied = try #require(store.snapshot)
        #expect(reapplied.unconfirmed == nil)
        #expect(reapplied.localRules == [local])
        #expect(daemon.commands == ["add_local_rule"])
    }

    @Test func busyRoutingKeepsEditorOpenWithoutReportingADuplicate() async throws {
        let daemon = TestDaemon()
        daemon.routing = off
        daemon.errors["add_local_rule"] = busy
        try await daemon.start(snapshot: #""stage":"connecting","mode":"tun""#)
        let store = RoutingStore(client: daemon.client)
        #expect(await !store.update(.add(local)))
        #expect(store.snapshot?.localRules == [])
        #expect(daemon.commands == ["add_local_rule"])
        #expect(store.notice == "Routing is busy. Try again shortly.")
    }

    @Test(arguments: ["refresh_subscription", "delete_subscription"])
    func subscriptionEditsDistinguishBusyFromSaved(op: String) async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let daemon = TestDaemon()
        daemon.supportsDeletion = true
        daemon.supportsRefresh = true
        daemon.errors[op] = busy
        let deleted = op == "delete_subscription"
        daemon.subscriptions =
            deleted ? "[]" : #"[{"id":"sub","url":"https://north.test","node_count":3}]"#
        try await daemon.start(snapshot: #""stage":"connected","mode":"proxy""#)
        let store = PortalStore(client: daemon.client, defaults: defaults)
        let key = PortalSubscription.nameKey("sub")
        store.rename(key, to: "North")
        var changes = 0
        store.onChange = { changes += 1 }
        let change: PortalChange =
            deleted ? .deleteSubscription("sub") : .refreshSubscription("sub")
        #expect(await !store.update(change))
        #expect(store.notice == RoutingStore.busyMessage)
        #expect(store.names[key] == "North")
        #expect(changes == 0)

        daemon.errors[op] = notApplied
        daemon.savedDestination("oslo")
        #expect(await store.update(change))
        #expect(store.notice == RoutingStore.savedWarning)
        #expect(store.list?.subscriptions.count == (deleted ? 0 : 1))
        #expect(store.names[key] == (deleted ? nil : "North"))
        #expect(store.catalogRevision == 1)
        #expect(changes == 1)
        #expect(daemon.commands == [op, op])
    }

    @Test func unavailableGroupsPointToTheRightRoutingControl() throws {
        for (detail, expected) in [
            (#"{"reason":"missing_local_group","kind":"geoip","target":"lost"}"#, "GeoIP “lost”"),
            (#"{"reason":"missing_provider_group"}"#, "provider rules"),
        ] {
            let json = #"{"code":"invalid_request","message":"private","detail":\#(detail)}"#
            let failure = try JSONDecoder().decode(DaemonFailure.self, from: Data(json.utf8))
            let message = ConnectionMessage.failure(
                for: .connect("test"), failure, managedHelper: true
            ).text
            #expect(message.contains("Settings → Routing"))
            #expect(message.contains(expected))
            #expect(!message.contains("private"))
        }
    }

    @Test func missingGeoGroupKeepsPreviousProviderAndHidesDiagnostics() async throws {
        let daemon = TestDaemon()
        daemon.routing = #"""
            {"result":"routing","sources":[
              {"source":{"id":"sub","fetched_at_ms":42,"policy":1},"selected":false},
              {"source":{"id":"sub","fetched_at_ms":42,"policy":2},"selected":true}
            ],"local_rules":[]}
            """#
        try await daemon.start(snapshot: #""stage":"disconnected""#, reject: true)
        let store = RoutingStore(client: daemon.client)
        #expect(await !store.update(.source(source)))
        #expect(store.snapshot?.sources.first(where: \.selected)?.source.policy == 2)
        #expect(
            store.notice
                == "The installed Xray data is missing a GeoSite or GeoIP group. Your selection hasn’t changed."
        )
    }

    @Test func providerListIncludesEveryRowAndRejectsIncompletePages() async throws {
        let block = ProviderRule(target: "bittorrent", kind: .protocol, route: .block)
        var offsets: [UInt32] = []
        let rows = try await RoutingStore.collectRules { offset in
            offsets.append(offset)
            return ProviderRules(rules: offset == 0 ? [block, block] : [direct], total: 3)
        }
        #expect(offsets == [0, 2])
        #expect(rows == [block, block, direct])
        for badPage in [
            ProviderRules(rules: [], total: 2), ProviderRules(rules: [block], total: 1),
            ProviderRules(rules: [block, direct], total: 2),
        ] {
            await #expect(throws: DaemonProtocolError.unexpectedFrame) {
                try await RoutingStore.collectRules { offset in
                    offset == 0 ? ProviderRules(rules: [direct], total: 2) : badPage
                }
            }
        }
    }

    @Test func typedGroupNamesUseBareCodesAndDistinctNamespaces() throws {
        for invalid in ["", "  ", "geoip:ru", "geosite:news", "not a group"] {
            #expect(RuleDraft(kind: .geosite, target: invalid).rule() == nil)
        }
        #expect(RuleDraft(kind: .geosite, target: " Category-RU ").rule()?.target == "category-ru")
        #expect(RuleDraft(kind: .geoip, target: " RU ").rule()?.target == "ru")
        let site = try #require(RuleDraft(kind: .geosite, target: "PRIVATE", route: .block).rule())
        let routing = Routing(
            sources: [], localRules: [site], sourcesOmitted: nil, unconfirmed: nil)
        #expect(
            routing.matching(LocalRule(kind: .geosite, target: "private", route: .direct)) == site)
        #expect(routing.matching(LocalRule(kind: .geoip, target: "private", route: .direct)) == nil)
    }

    @Test func addressAndNetworkSpellings() {
        for host in ["192.0.2.1", "2001:DB8::1", "::1", "::", "2001:db8::192.0.2.1"] {
            #expect(RuleDraft(kind: .ip, target: " \(host) ").rule()?.target == host)
            #expect(RuleDraft(kind: .cidr, target: host).rule() == nil)
        }
        for host in [
            "", "192.0.2.1/32", "192.0.2.256", "127.1", "0127.0.0.1", "0x7f.0.0.1", "1", "[::1]",
            "::1%lo0", "::ffff:192.0.2.1", "::ffff:c000:201", "::192.00.2.1", "::1\0foo",
            "host.test",
        ] {
            #expect(RuleDraft(kind: .ip, target: host).rule() == nil)
        }
        for network in [
            "0.0.0.0/0", "::/0", "192.0.2.128/25", "2001:db8::/32", "2001:db8:0:0:8000::/65",
            "192.0.2.1/32", "2001:db8::1/128",
        ] {
            #expect(RuleDraft(kind: .cidr, target: network).rule()?.target == network)
        }
        for invalid in [
            "/0", "::/", ":://0", "::/-1", "::/+1", "::/01", "::/129", "::1/0",
            "::ffff:c000:201/128", "2001:db8::1/32", "2001:db8:0:0:4000::/65", "192.0.2.1/33",
            "10.1.2.3/8", "192.0.2.255/25",
        ] {
            #expect(RuleDraft(kind: .cidr, target: invalid).rule() == nil)
        }
    }

    @Test func duplicateHostsIncludeSingleAddressNetworks() {
        for (host, single, range) in [
            ("192.0.2.1", "192.0.2.1/32", "192.0.2.0/24"),
            ("2001:DB8:0::1", "2001:db8::1/128", "2001:db8::/32"),
        ] {
            let ip = LocalRule(kind: .ip, target: host, route: .selectedProxy)
            let network = LocalRule(kind: .cidr, target: single, route: .direct)
            let subnet = LocalRule(kind: .cidr, target: range, route: .block)
            for (saved, proposed) in [(ip, network), (network, ip)] {
                let routing = Routing(
                    sources: [], localRules: [saved], sourcesOmitted: nil, unconfirmed: nil)
                #expect(routing.matching(proposed) == saved)
                #expect(routing.matching(subnet) == nil)
            }
        }
    }

    @Test func domainSpellings() {
        #expect(RuleDraft.domain(" EXAMPLE.Test. ") == "example.test")
        #expect(RuleDraft.domain("bücher.test") == "xn--bcher-kva.test")
        #expect(RuleDraft.domain("intranet") == "intranet")
        for invalid in [
            "", " ", ".", "localhost..", "a..test", "-a.test", "a-.test", "a_b.test",
            "*.test", "foo.test:80", "//foo.test", "foo.test/path", "name@foo.test",
            "https://example.test", "foo%2Etest", "a b.test", "192.0.2.1", "::1", "[::1]",
            String(repeating: "x", count: 64) + ".test",
            String(repeating: "a.", count: 128) + "test",
        ] {
            #expect(RuleDraft.domain(invalid) == nil)
        }
    }
}
