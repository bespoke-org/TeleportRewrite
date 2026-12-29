import DaemonClient
import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
struct SetupFlowTests {
    private let daemon = TestDaemon()
    private let flow = SetupFlow()

    private func withSetup(_ test: (ConnectionModel) async throws -> Void) async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        daemon.routing = #"{"result":"routing","sources":[],"local_rules":[]}"#
        try await daemon.start(snapshot: #""stage":"disconnected""#, holdAcknowledgement: true)
        let model = ConnectionModel(client: daemon.client, defaults: defaults)
        try await waitUntil { model.status.stage == .disconnected }
        #expect(flow.step == .welcome)
        await flow.advance(model) { Issue.record("Finished before link entry") }
        #expect(flow.step == .link)
        try await test(model)
    }

    @Test func skipAndBackClearDraftsAndNeverSelectOrConnect() async throws {
        try await withSetup { model in
            flow.link = "trojan://fake@portal.test:443?security=tls"
            flow.back()
            #expect(flow.link.isEmpty && flow.step == .welcome)
            await flow.advance(model) { Issue.record("Finished early") }
            flow.link = "https://example.invalid/feed"
            flow.skipLink()
            #expect(flow.link.isEmpty && flow.step == .routing)
            #expect(flow.preset.rule == nil)
            var flights = 0
            for _ in 0..<2 { await flow.advance(model) { flights += 1 } }
            #expect(flights == 1)
            #expect(daemon.commands.isEmpty)
        }
    }

    @Test func addThenBackPreservesSavedPortalButNotCredentials() async throws {
        try await withSetup { model in
            daemon.linkImport = #"{"result":"nodes_imported","ids":["oslo"]}"#
            flow.link = "trojan://fake@portal.test:443?security=tls"
            let adding = Task.immediate {
                await flow.advance(model) { Issue.record("Finished early") }
            }
            #expect(flow.busy)
            flow.skipLink()
            flow.back()
            #expect(flow.step == .link)
            daemon.savedDestination("warsaw")
            await adding.value
            #expect(flow.step == .routing && flow.link.isEmpty)
            flow.preset = .russia
            flow.back()
            #expect(flow.preset == .none)
            #expect(flow.step == .link && flow.link.isEmpty)
            #expect(model.portals.list?.savedNodeID == "warsaw")
            #expect(daemon.commands == ["import_link_if_missing"])
        }
    }

    @Test func skippedLinkStillOffersOneOptionalRuleAndWaitsForSave() async throws {
        try await withSetup { model in
            #expect(
                SetupPreset.russia.rule
                    == LocalRule(kind: .geosite, target: "category-ru", route: .direct))
            #expect(
                SetupPreset.china.rule == LocalRule(kind: .geosite, target: "cn", route: .direct))
            flow.skipLink()
            flow.preset = .china
            var flights = 0
            let saving = Task.immediate { await flow.advance(model) { flights += 1 } }
            try await waitUntil { !daemon.commands.isEmpty }
            await flow.advance(model) { flights += 1 }
            #expect(flow.busy && flights == 0)
            daemon.acknowledge()
            await saving.value
            #expect(flights == 1)
            #expect(daemon.commands == ["add_local_rule"])
        }
    }

    @Test(arguments: ["conflict", "invalid_request"])
    func rejectedRuleKeepsSetupOpenWithoutChangingProviderOrShowingDiagnostics(code: String)
        async throws
    {
        try await withSetup { model in
            daemon.errors["add_local_rule"] =
                #"{"code":"\#(code)","message":"private","detail":{"reason":"missing_local_group","kind":"geosite","target":"category-ru"}}"#
            flow.skipLink()
            flow.preset = .russia
            await flow.advance(model) { Issue.record("Finished after failed save") }
            let message = try #require(flow.notice)
            #expect(!message.contains("private"))
            #expect(flow.step == .routing && !flow.busy)
            #expect(model.portals.routing.notice == nil)
            #expect(daemon.commands == ["add_local_rule"])
        }
    }
}
