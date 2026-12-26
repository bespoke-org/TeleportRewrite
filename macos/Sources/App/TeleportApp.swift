import SwiftUI

@main
enum TeleportMain {
    static func main() async {
        let bundle = Bundle.main.bundleURL
        if DiskImageLaunch.requiresInstallation(at: bundle) {
            if CommandLine.arguments.dropFirst().first?.hasPrefix("--") == true {
                print("Run Teleport maintenance commands from the installed app.")
                exit(EXIT_FAILURE)
            }
            await DiskImageLaunch(source: bundle, applications: .applicationDirectory).prompt()
            return
        }

        // Manage SMAppService registrations from their owning bundle.
        // Do this before constructing the menu, which starts observing the agent.
        let role: BundledService.Role
        switch CommandLine.arguments.dropFirst().first {
        case "--uninstall-cli":
            do {
                let tool = CommandLineTool()
                if tool.status == .installed { try await tool.setInstalled(false) }
            } catch {
                print(
                    "Could not remove the Teleport command line tool. \(error.localizedDescription)"
                )
                exit(EXIT_FAILURE)
            }
            return
        case "--unregister-services":
            do {
                try await BundledService(.userAgent).unregister()
                try await BundledService(.networkHelper).unregister()
                try BackgroundServices.unregisterLoginItem()
            } catch {
                print("Could not unregister Teleport services. \(error.localizedDescription)")
                exit(EXIT_FAILURE)
            }
            return
        case "--repair-agent": role = .userAgent
        case "--repair-helper": role = .networkHelper
        default:
            // ConnectionModel and AppIconSettings read preferences during initialization.
            await PreferenceMigration(
                oldDomain: "dev.bespoke.teleport.rewrite.menubar",
                newDomain: "dev.bespoke.teleport.menubar"
            ).run(in: .standard, servicesRemoved: previousServicesRemoved)
            return TeleportApp.main()
        }

        switch await BundledService(role).reregister() {
        case .enabled: break
        case .requiresApproval:
            print("Allow Teleport in System Settings → Login Items & Extensions.")
        case .failed:
            print("Could not renew the Teleport service registration for \(role).")
            exit(EXIT_FAILURE)
        }
    }

    @concurrent
    private static func previousServicesRemoved() async -> Bool {
        (try? BundledService.requirePreviousServicesRemoved()) != nil
    }
}

struct TeleportApp: App {
    @State private var model = ConnectionModel()
    private let appIcon = AppIconSettings()

    var body: some Scene {
        MenuBarExtra {
            MenuBarView(model: model)
        } label: {
            MenuBarLabel(connected: model.status.isVPNConnected, warning: model.protectionWarning)
        }
        .menuBarExtraStyle(.window)

        Settings {
            SettingsView(model: model)
                .environment(appIcon)
                .onAppear {
                    NSApp.setActivationPolicy(.regular)
                    // Finish dismissing the menu bar popover before requesting focus.
                    Task { @MainActor in
                        guard NSApp.activationPolicy() == .regular else { return }
                        NSApp.activate()
                    }
                }
                .onDisappear { NSApp.setActivationPolicy(.accessory) }
        }
        .windowToolbarStyle(.unified(showsTitle: false))
        .windowResizability(.contentSize)
    }
}
