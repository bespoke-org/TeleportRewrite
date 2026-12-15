import SwiftUI
import Testing

@testable import TeleportMenuBar

@MainActor
struct SettingsViewTests {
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
