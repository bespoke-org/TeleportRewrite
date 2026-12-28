import SwiftUI
import Testing

@testable import TeleportMenuBar

@MainActor
struct SettingsViewTests {
    @Test func switchingPanesKeepsGeneralControlsAndPendingPortalRead() async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let icons = AppIconSettings(
            app: FileManager.default.temporaryDirectory, defaults: defaults, dark: false)
        let daemon = TestDaemon()
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        let model = ConnectionModel(client: daemon.client, defaults: defaults)
        defaults.set(SettingsPage.about.rawValue, forKey: "settingsPage")
        let view = SettingsView(model: model)
            .environment(icons).environment(AppUpdates()).defaultAppStorage(defaults)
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
        func select(_ page: SettingsPage) {
            defaults.set(page.rawValue, forKey: "settingsPage")
            host.layoutSubtreeIfNeeded()
            #expect(picker(in: host) === original)
            #expect(original.isEnabled == (page == .general))
        }

        select(.general)
        try await waitUntil { model.portals.busy }
        select(.portals)
        daemon.savedDestination("oslo")
        try await waitUntil { !model.portals.busy }
        #expect(model.portals.list?.savedNodeID == "oslo")
        select(.routing)
        select(.about)
        select(.general)
    }
}
