import SwiftUI

@main
struct TeleportApp: App {
    @State private var model = ConnectionModel()

    var body: some Scene {
        MenuBarExtra {
            MenuBarView(model: model)
        } label: {
            Image(
                nsImage: model.status.isVPNConnected
                    ? MenuBarIcon.connected : MenuBarIcon.disconnected
            )
            .accessibilityLabel("Teleport")
            .accessibilityIdentifier("teleportStatusItem")
        }
        .menuBarExtraStyle(.window)

        Settings {
            SettingsView(model: model)
        }
        .windowResizability(.contentSize)
    }
}
