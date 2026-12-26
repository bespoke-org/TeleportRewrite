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

    @Test(arguments: [false, true])
    func routingShowsBothAppearancesAndSerializesRapidChanges(unconfirmed: Bool) async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let daemon = TestDaemon()
        daemon.subscriptions =
            #"[{"id":"sub","url":"https://north.test","profile_title":"North","node_count":3,"fetched_at_ms":42}]"#
        daemon.routing = off
        daemon.providerRules =
            #"{"result":"provider_rules","rules":[{"target":"cdn.test","kind":"subdomains","route":"direct"}],"total":1}"#
        try await daemon.start(snapshot: #""stage":"disconnected""#, holdAcknowledgement: true)
        let store = PortalStore(client: daemon.client, defaults: defaults)
        daemon.savedDestination("oslo")
        await store.load()
        await store.routing.load()
        let options = ProviderOption.options(
            for: try #require(store.routing.snapshot),
            list: store.list, names: store.names)
        #expect(
            options == [ProviderOption(id: source, name: "North", selected: false, available: true)]
        )
        #expect(daemon.commands.isEmpty)
        let update = Task.immediate { await store.routing.update(.source(source)) }
        #expect(store.routing.saving)
        #expect(await !store.routing.update(.source(nil)))
        let selected = off.replacingOccurrences(of: "false", with: "true")
        daemon.routing =
            unconfirmed
            ? selected.replacingOccurrences(
                of: #""local_rules":[]"#, with: #""local_rules":[],"unconfirmed":true"#)
            : selected
        daemon.acknowledge()
        #expect(await update.value)
        #expect(store.routing.snapshot?.sources.first?.selected == true)
        #expect(store.routing.snapshot?.unconfirmed == (unconfirmed ? true : nil))
        #expect(daemon.commands == ["set_routing_source"])
        #expect(try await store.routing.rules(for: source) == [direct])
        #expect(daemon.commands == ["set_routing_source"])
        for appearance in [NSAppearance.Name.aqua, .darkAqua] {
            let view = RoutingSettings(store: store, selected: false, connection: nil)
                .frame(width: 520).fixedSize(horizontal: false, vertical: true)
            let host = NSHostingView(rootView: view)
            host.appearance = NSAppearance(named: appearance)
            host.setFrameSize(host.fittingSize)
            host.layoutSubtreeIfNeeded()
            #expect((461...463).contains(host.frame.height))
            #expect(host.frame.width == 520)
        }
    }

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

    @Test func localRulesDoNotRequirePortalMetadata() async throws {
        let daemon = TestDaemon()
        daemon.routing = off
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let store = RoutingStore(client: daemon.client)
        await store.load()
        let snapshot = try #require(store.snapshot)
        #expect(snapshot.capabilities.contains(.addLocalRule))
        #expect(snapshot.capabilities.contains(.removeLocalRules))
        #expect(
            ProviderOption.options(for: snapshot, list: nil, names: [:]).allSatisfy {
                !$0.available
            })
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

    @Test(arguments: ["conflict", "not_found"])
    func staleApprovalReloadsSubscriptionMetadataWithoutRetrying(code: String) async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let daemon = TestDaemon()
        daemon.subscriptions =
            #"[{"id":"sub","url":"https://north.test","profile_title":"North","node_count":3,"fetched_at_ms":42}]"#
        daemon.routing = off
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let store = PortalStore(client: daemon.client, defaults: defaults)
        daemon.savedDestination("oslo")
        await store.load()
        await store.routing.load()
        let original = try #require(store.routing.snapshot?.sources.first?.source)

        daemon.routing = off.replacingOccurrences(of: "42", with: "43")
        daemon.subscriptions =
            #"[{"id":"sub","url":"https://north.test","profile_title":"New","node_count":3,"fetched_at_ms":43}]"#
        daemon.errors["set_routing_source"] = #"{"code":"\#(code)","message":"private"}"#
        daemon.savedDestination("oslo")
        #expect(await !store.routing.update(.source(original)))
        let options = ProviderOption.options(
            for: try #require(store.routing.snapshot), list: store.list, names: store.names)
        let option = try #require(options.first)
        #expect(option.id.fetchedAtMs == 43)
        #expect(option.available)
        #expect(option.name == "New")
        #expect(store.routing.notice == "The provider rules changed. Select the set again.")
        #expect(daemon.commands == ["set_routing_source"])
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

    @Test func offPreservesLocalRulesAndCheckerReportsOverrides() async throws {
        let daemon = TestDaemon()
        daemon.routing = off
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let store = RoutingStore(client: daemon.client)
        await store.load()
        daemon.routing = off.replacingOccurrences(
            of: "[]", with: #"[{"kind":"subdomains","target":"cdn.test","route":"block"}]"#)
        #expect(await store.update(.add(local)))
        #expect(await store.update(.source(nil)))
        let routing = try #require(store.snapshot)
        #expect(routing.localRules == [local])
        #expect(routing.matching(local) == local)
        daemon.domainCheck =
            #"{"result":"domain_check","decision":{"route":"block","origin":"local","matched":"cdn.test","overrides":"direct","protected":false}}"#
        let decision = try await store.check("www.cdn.test", mode: .proxy)
        #expect(decision.detail(provider: "North") == "Overrides North’s Direct rule · cdn.test")
        daemon.routing = off
        #expect(await store.update(.remove([local])))
        #expect(store.snapshot?.localRules == [])
        #expect(daemon.commands == ["add_local_rule", "set_routing_source", "remove_local_rules"])
    }

    @Test func namesRespectOverridesRevisionsAndDuplicateLabels() {
        let sources = [
            ProviderSource(source: source, portal: "East", selected: false),
            ProviderSource(
                source: .init(id: "sub", fetchedAtMs: 42, policy: 2), portal: "East", selected: true
            ),
            ProviderSource(
                source: .init(id: "stale", fetchedAtMs: 1, policy: 1), portal: nil, selected: false),
        ]
        let list = DestinationList(
            nodes: [],
            subscriptions: ["sub", "stale"].map { id in
                PortalSubscription(
                    id: id, host: "north.test", nodeCount: 2, updated: nil,
                    announcement: nil, usage: nil, profileTitle: "Off", fetchedAtMs: 42)
            })
        let options = ProviderOption.options(
            for: Routing(sources: sources, localRules: [], sourcesOmitted: nil, unconfirmed: nil),
            list: list,
            names: [PortalSubscription.nameKey("sub"): "Home"])
        #expect(options.map(\.name) == ["Home — East", "Home — East (2)", "Off (2)"])
        #expect(options.map(\.available) == [true, true, false])
        #expect(options.first(where: \.selected)?.id.policy == 2)
    }

    @Test func providerPickerOffersOnlyOffWithoutUsableSources() {
        let store = RoutingStore(client: nil)
        let option = ProviderOption(id: source, name: "North", selected: false, available: true)
        let stale = ProviderOption(id: source, name: "South", selected: false, available: false)
        let selected = ProviderOption(id: source, name: "South", selected: true, available: false)
        func picker(_ options: [ProviderOption], writable: Bool = true) -> ProviderPicker {
            ProviderPicker(
                routing: store, options: options, capabilities: writable ? [.setRoutingSource] : [])
        }
        for view in [picker([]), picker([stale]), picker([option], writable: false)] {
            #expect(!view.canChangeSource)
            #expect(view.menuOptions.isEmpty)
        }
        #expect(picker([option]).canChangeSource)
        #expect(picker([selected]).canChangeSource)
        let readOnly = picker([selected], writable: false)
        #expect(!readOnly.canChangeSource)
        #expect(readOnly.menuOptions == [selected])
    }

    @Test func tableShowsMatchSyntaxWithoutChangingTheStoredTargets() {
        let cases: [(RuleKind, String, String)] = [
            (.exact, "cdn.test", "cdn.test"),
            (.subdomains, "cdn.test", "*.cdn.test"),
            (.ip, "2001:db8::1", "2001:db8::1"),
            (.cidr, "192.0.2.0/24", "192.0.2.0/24"),
            (.geosite, "category-ru", "geosite:category-ru"),
            (.geoip, "ru", "geoip:ru"),
            (.contains, "cdn", "keyword:cdn"),
            (.protocol, "bittorrent", "protocol:bittorrent"),
        ]
        for (kind, target, label) in cases {
            let rule = ProviderRule(target: target, kind: kind, route: .block)
            let row = RuleRows(local: [], provider: [rule]).items[0]
            #expect(row.target == label)
            #expect(row.value.target == target)
        }
        let row = RuleRows(local: [local], provider: []).items[0]
        #expect(row.target == "*.cdn.test")
        #expect(row.description == "cdn.test and all its subdomains")
        #expect(row.id.localRule == local)
    }

    @Test func unicodeTargetsPreserveTheASCIIIdentityAndOnlyDecodeDomains() {
        let local = LocalRule(kind: .exact, target: "xn--e1afmkfd.xn--p1ai", route: .block)
        let provider = [RuleKind.subdomains, .contains, .geosite].map {
            ProviderRule(target: "xn--p1ai", kind: $0, route: .direct)
        }
        let rows = RuleRows(local: [local], provider: provider)
        #expect(
            rows.items.map(\.target) == [
                "пример.рф", "*.рф", "keyword:xn--p1ai", "geosite:xn--p1ai",
            ])
        #expect(rows.items[0].id.localRule == local)
        #expect(rows.items[0].asciiHint == local.target)
        #expect(rows.items[1].asciiHint == "*.xn--p1ai")
        #expect(RuleDraft.displayDomain("www.xn--bcher-kva.test") == "www.bücher.test")
        #expect(RuleDraft.displayDomain("xn--.test") == "xn--.test")
        #expect(RuleDraft.domain(rows.items[0].target) == local.target)
    }

    @Test func multiSelectionOnlyRemovesLocalRulesInOneRequest() async throws {
        let other = LocalRule(kind: .ip, target: "192.0.2.1", route: .direct)
        let selected: Set<RuleSelection> = [
            .local(local), .provider(0), .local(other), .provider(1),
        ]
        #expect(Set(selected.localRules) == [local, other])
        #expect(Set([RuleSelection.provider(0)]).localRules.isEmpty)
        let daemon = TestDaemon()
        daemon.routing = off
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let store = RoutingStore(client: daemon.client)
        #expect(await store.update(.remove(selected.localRules)))
        #expect(daemon.commands == ["remove_local_rules"])
    }

    @Test func headerSortOnlyReordersDisplayAndKeepsSelectionIdentity() {
        let rule = LocalRule(kind: .exact, target: "z.test", route: .selectedProxy)
        let other = ProviderRule(target: "xn--bcher-kva.test", kind: .exact, route: .block)
        let list = [other, direct, direct]
        let normal = RuleRows(local: [rule], provider: list)
        let keys: [KeyPath<RuleRows.Row, String> & Sendable] = [\.target, \.route, \.source]
        for key in keys {
            for order in [SortOrder.forward, .reverse] {
                let sorted = RuleRows(
                    local: [rule], provider: list,
                    sort: KeyPathComparator(key, comparator: .localizedStandard, order: order))
                let expected = normal.items.map { $0[keyPath: key] }.sorted {
                    $0.localizedStandardCompare($1)
                        == (order == .forward ? .orderedAscending : .orderedDescending)
                }
                #expect(sorted.items.map { $0[keyPath: key] } == expected)
                #expect(sorted.items.compactMap { $0.id.localRule } == [rule])
                #expect(
                    sorted.items.filter { $0.value == direct }.map(\.id) == [
                        .provider(1), .provider(2),
                    ])
                #expect(
                    sorted.index(of: .local(rule))
                        == sorted.items.firstIndex { $0.id == .local(rule) })
            }
        }
        #expect(normal.items.map(\.id) == [.local(rule), .provider(0), .provider(1), .provider(2)])
    }

    @Test func combinedRulesKeepLocalOverridesAndRepeatedProviderRowsDistinct() {
        let rows = RuleRows(local: [local], provider: [direct, direct])
        let first = rows.items[0]
        #expect(rows.count == 3)
        #expect(first.id.localRule == local)
        #expect(first.value.route == .block)
        #expect(first.value.target == direct.target)
        #expect(rows.items[1].value == direct)
        #expect(rows.items[1].id.localRule == nil)
        #expect(rows.items[2].id != rows.items[1].id)
        #expect(rows.index(of: rows.items[2].id) == 2)

        let off = RuleRows(local: [local], provider: [])
        #expect(off.count == 1)
        #expect(off.index(of: first.id) == 0)
        #expect(off.index(of: rows.items[1].id) == nil)
        let removed = RuleRows(local: [], provider: [direct])
        #expect(removed.index(of: first.id) == nil)
        #expect(removed.items[0].id.localRule == nil)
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

    @Test func typingTargetsAndChangingRoutesKeepsTheSheetSize() {
        let store = RoutingStore(client: nil)
        for kind in LocalKind.allCases {
            for route in Route.allCases {
                let draft = RuleDraft(kind: kind, target: "test", route: route)
                let sheet = AddLocalRuleSheet(routing: store, item: draft) { _ in }
                let host = NSHostingView(rootView: sheet)
                #expect(host.fittingSize == NSSize(width: 420, height: 232))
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

    @Test func checkerClearsPreviousDecisionWhenTheNextCheckStalls() async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let daemon = TestDaemon()
        daemon.routing = off
        daemon.domainCheck =
            #"{"result":"domain_check","decision":{"origin":"xray","route":"direct","protected":false}}"#
        try await daemon.start(
            snapshot: #""stage":"connected","mode":"tun""#, holdAcknowledgement: true)
        let store = PortalStore(client: daemon.client, defaults: defaults)
        let pane = DomainChecker(store: store, connection: nil, provider: nil, active: true)
            .defaultAppStorage(defaults).transaction { $0.disablesAnimations = true }
        let host = NSHostingView(rootView: pane)
        host.frame = NSRect(x: 0, y: 0, width: 440, height: 68)
        host.layoutSubtreeIfNeeded()
        func textField(in view: NSView) -> NSTextField? {
            if let field = view as? NSTextField, field.isEditable { return field }
            return view.subviews.lazy.compactMap { textField(in: $0) }.first
        }
        let field = try #require(textField(in: host))
        func type(_ value: String) {
            field.stringValue = value
            field.delegate?.controlTextDidChange?(
                Notification(name: NSControl.textDidChangeNotification, object: field))
            host.layoutSubtreeIfNeeded()
        }

        // The field gives up space to the badge. Compare to its own full width.
        let fullWidth = field.frame.width
        func hasBadge() -> Bool {
            host.layoutSubtreeIfNeeded()
            return field.frame.width < fullWidth
        }

        daemon.acknowledge()
        type("first.test")
        try await waitUntil { hasBadge() }
        type("second.test")
        #expect(hasBadge())
        try await waitUntil { daemon.domainChecks == 2 }
        #expect(!hasBadge())
        daemon.acknowledge()
        try await waitUntil { hasBadge() }
    }

    @Test func checkerDistinguishesProtectionAndUncertainty() {
        let protected = RouteDecision(
            route: .selectedProxy, origin: .provider, matched: "x.test", overrides: nil,
            protected: true, source: source)
        let known = ProviderOption(id: source, name: "North", selected: true, available: true)
        let stale = ProviderOption(
            id: .init(id: source.id, fetchedAtMs: 43, policy: 1), name: "Old", selected: true,
            available: true)
        #expect(protected.providerName(matching: known) == "North")
        #expect(protected.providerName(matching: stale) == nil)
        #expect(
            protected.detail(provider: "North")
                == "Kill Switch replaces Direct · North · x.test")
        let same = RouteDecision(
            route: .direct, origin: .local, matched: "x.test", overrides: .direct, protected: false,
            source: nil)
        #expect(same.detail(provider: "North") == "Local · x.test")
        let unknown = RouteDecision(
            route: nil, origin: .unknown, matched: nil, overrides: nil, protected: false,
            source: nil)
        #expect(unknown.providerName(matching: known) == nil)
        #expect(unknown.title == "Unknown")
        #expect(unknown.detail(provider: nil).contains("couldn’t predict"))
        let knownRoute = RouteDecision(
            route: .block, origin: .unknown, matched: nil, overrides: nil, protected: false,
            source: nil)
        #expect(knownRoute.title == "Block")
        #expect(knownRoute.detail(provider: nil).contains("All possible matches"))
    }

    @Test func checkerDistinguishesLiveDecisionsFromIPUncertainty() async throws {
        let daemon = TestDaemon()
        daemon.routing = off
        try await daemon.start(snapshot: #""stage":"connected","mode":"proxy""#)
        let store = RoutingStore(client: daemon.client)
        daemon.domainCheck =
            #"{"result":"domain_check","decision":{"origin":"xray","route":"direct","protected":false}}"#
        let live = try await store.check("cdn.test", mode: .proxy)
        #expect(live.title == "Direct")
        #expect(live.matched == nil)
        #expect(live.detail(provider: "North").contains("Active Xray"))
        #expect(!live.detail(provider: "North").contains("North"))
        daemon.domainCheck =
            #"{"result":"domain_check","decision":{"origin":"depends_on_ip","route":null,"protected":false}}"#
        let uncertain = try await store.check("cdn.test", mode: .tun)
        #expect(uncertain.title == "Depends on IP")
        #expect(uncertain.route == nil)
        #expect(uncertain.detail(provider: nil).contains("destination IP address"))
    }
}
