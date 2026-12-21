import SwiftUI
import Testing

@testable import TeleportMenuBar

@MainActor
struct SettingsViewTests {
    @Test func routingShowsBothAppearancesAndSerializesRapidChanges() async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let daemon = TestDaemon()
        daemon.subscriptions =
            #"[{"id":"sub","url":"https://north.test","profile_title":"North","node_count":3,"fetched_at_ms":42,"tcp_routing":{"enabled":false,"portals":2,"direct":["domain:example.test","geosite:category-ru"]}}]"#
        try await daemon.start(snapshot: #""stage":"disconnected""#, holdAcknowledgement: true)
        let store = PortalStore(client: daemon.client, defaults: defaults)
        daemon.savedDestination("oslo")
        await store.load()
        #expect(store.list?.subscriptions.first?.tcpRouting?.enabled == false)
        for appearance in [NSAppearance.Name.aqua, .darkAqua] {
            let view = RoutingSettings(store: store, selected: false).frame(width: 520).fixedSize(
                horizontal: false, vertical: true)
            let host = NSHostingView(rootView: view)
            host.appearance = NSAppearance(named: appearance)
            host.setFrameSize(host.fittingSize)
            host.layoutSubtreeIfNeeded()
            #expect(host.frame.height > 160 && host.frame.height <= 540)
        }
        let update = Task {
            await store.update(.setTcpRouting("sub", enabled: true, fetchedAtMs: 42))
        }
        for _ in 0..<100 where !store.busy { try await Task.sleep(for: .milliseconds(5)) }
        #expect(store.busy)
        let accepted = await store.update(.setTcpRouting("sub", enabled: false, fetchedAtMs: 42))
        #expect(!accepted)
        daemon.subscriptions = daemon.subscriptions?.replacingOccurrences(of: "false", with: "true")
        daemon.savedDestination("oslo")
        daemon.acknowledge()
        let success = await update.value
        #expect(success)
        #expect(store.list?.subscriptions.first?.tcpRouting?.enabled == true)
        #expect(daemon.commands == ["set_subscription_tcp_routing"])
    }

    @Test func switchingPanesKeepsGeneralControls() throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let icons = AppIconSettings(
            app: FileManager.default.temporaryDirectory, defaults: defaults, dark: false)
        let model = ConnectionModel(client: nil)
        let view = SettingsView(model: model).environment(icons).defaultAppStorage(defaults)
        let host = NSHostingView(rootView: view)
        host.frame = NSRect(x: 0, y: 0, width: 520, height: 440)

        func picker(in view: NSView) -> NSSegmentedControl? {
            if let control = view as? NSSegmentedControl,
                control.accessibilityLabel() == "Icon style"
            {
                return control
            }
            return view.subviews.lazy.compactMap { picker(in: $0) }.first
        }

        host.layoutSubtreeIfNeeded()
        let original = try #require(picker(in: host))
        for page in [SettingsPage.portals, .routing, .general] {
            defaults.set(page.rawValue, forKey: "settingsPage")
            host.layoutSubtreeIfNeeded()
            #expect(picker(in: host) === original)
            #expect(original.isEnabled == (page == .general))
        }
    }
}
