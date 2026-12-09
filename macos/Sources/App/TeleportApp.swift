import SwiftUI

@main
struct TeleportApp: App {
    @StateObject private var monitor = ConnectionMonitor()

    var body: some Scene {
        MenuBarExtra {
            PopoverView(monitor: monitor)
        } label: {
            Image(nsImage: monitor.status.isConnected ? MenuBarGlyph.connected : MenuBarGlyph.disconnected)
                .accessibilityLabel("Teleport")
                .accessibilityIdentifier("teleportStatusItem")
        }
        .menuBarExtraStyle(.window)

        Settings {
            SettingsView()
        }
        .windowResizability(.contentSize)
    }
}
