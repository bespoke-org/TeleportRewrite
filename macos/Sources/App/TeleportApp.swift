import SwiftUI

@main
enum TeleportMain {
    private(set) static var restoredServices = false
    private(set) static var firstLaunch = false

    static func main() {
        // After async recovery we may be inside a main-queue callback. Entering
        // NSApplicationMain there would starve all later main-queue work.
        var launch: Bool?
        Task { @MainActor in
            launch = await prepare()
            CFRunLoopStop(CFRunLoopGetMain())
        }
        while launch == nil { CFRunLoopRun() }
        if launch == true { TeleportApp.main() }
    }

    private static func prepare() async -> Bool {
        let bundle = Bundle.main.bundleURL
        let option = CommandLine.arguments.dropFirst().first
        let maintenance = option?.hasPrefix("--") == true
        if DiskImageLaunch.requiresInstallation(at: bundle) {
            if maintenance {
                print("Run Teleport maintenance commands from the installed app.")
                exit(EXIT_FAILURE)
            }
            await DiskImageLaunch(source: bundle, applications: .applicationDirectory).prompt()
            return false
        }

        if option == "--finish-reinstall" || option == "--finish-reinstall-with-helper" {
            guard AppUpdates.installed, ProcessInfo.processInfo.environment["TP_SOCKET"] == nil
            else { exit(EXIT_FAILURE) }
            let helper = option == "--finish-reinstall-with-helper"
            let transaction = UpdateTransaction()
            do {
                _ = try await transaction.recover(.reinstall(helper: helper))
            } catch {
                if await transaction.canRetryReinstall(after: error, helper: helper) {
                    exit(EX_TEMPFAIL)
                }
                print(error.localizedDescription)
                exit(EXIT_FAILURE)
            }
            return false
        }

        do {
            restoredServices = try await AppUpdates.recoverAtLaunch(maintenance: maintenance)
        } catch is CancellationError {
            return false
        } catch {
            let message = (error as? UpdateError ?? .recovery).localizedDescription
            if maintenance { print(message) } else { AppUpdates.report(message) }
            exit(EXIT_FAILURE)
        }

        // Manage SMAppService registrations from their owning bundle.
        // Do this before constructing the menu, which starts observing the agent.
        switch option {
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
            return false
        case "--unregister-services":
            do {
                try await BundledService(.userAgent).unregister()
                try await BundledService(.networkHelper).unregister()
                try BackgroundServices.unregisterLoginItem()
            } catch {
                print("Could not unregister Teleport services. \(error.localizedDescription)")
                exit(EXIT_FAILURE)
            }
            return false
        default:
            guard !maintenance else {
                print("Unknown Teleport maintenance command.")
                exit(EXIT_FAILURE)
            }
            // ConnectionModel and AppIconSettings read preferences during initialization.
            let newPreferences = await PreferenceMigration(
                oldDomain: "dev.bespoke.teleport.rewrite.menubar",
                newDomain: "dev.bespoke.teleport.menubar"
            ).run(in: .standard, servicesRemoved: previousServicesRemoved)
            if newPreferences, !restoredServices {
                firstLaunch = await InstalledServices.hasNoState()
            }
            return true
        }
    }

    @concurrent
    private static func previousServicesRemoved() async -> Bool {
        (try? BundledService.requirePreviousServicesRemoved()) != nil
    }
}

private final class AppDelegate: NSObject, NSApplicationDelegate {
    let model: ConnectionModel
    let showSetup: Bool
    private var visibleWindows = 0

    func windowOpened() {
        visibleWindows += 1
        NSApp.setActivationPolicy(.regular)
        // Finish dismissing the menu bar popover before requesting focus.
        Task { @MainActor in
            if NSApp.activationPolicy() == .regular { NSApp.activate() }
        }
    }

    func windowClosed() {
        visibleWindows -= 1
        if visibleWindows == 0 { NSApp.setActivationPolicy(.accessory) }
    }

    override init() {
        let migration = LegacyMigration()
        showSetup = TeleportMain.firstLaunch && migration == nil
        model = ConnectionModel(
            allowAutoConnect: !showSetup && !TeleportMain.restoredServices
                && migration?.shouldOffer != true)
        model.migration = migration
        super.init()
    }
    let updates = AppUpdates()

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        updates.shouldTerminate()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        updates.start(model: model)
        if let migration = model.migration, migration.shouldOffer { migration.start(model) }
    }
}

struct TeleportApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    private var model: ConnectionModel { delegate.model }
    private let appIcon = AppIconSettings()

    var body: some Scene {
        MenuBarExtra {
            if model.preparingUpdate {
                HStack {
                    ProgressView().controlSize(.small)
                    Button("Show Update", action: delegate.updates.check)
                }.padding()
            } else {
                MenuBarView(model: model)
                    .disabled(
                        model.migration?.running == true && model.status.stage == .disconnected)
            }
        } label: {
            MenuBarLabel(connected: model.status.isVPNConnected, warning: model.protectionWarning)
        }
        .menuBarExtraStyle(.window)

        Settings {
            SettingsView(model: model)
                .environment(appIcon)
                .environment(delegate.updates)
                .disabled(model.preparingUpdate || model.migration?.running == true)
                .onAppear { delegate.windowOpened() }
                .onDisappear { delegate.windowClosed() }
        }
        .windowToolbarStyle(.unified(showsTitle: false))
        .windowResizability(.contentSize)

        Window("Set Up Teleport", id: "onboarding") {
            OnboardingView(model: model)
                .environment(appIcon)
                .disabled(model.preparingUpdate || model.migration?.running == true)
                .onAppear { delegate.windowOpened() }
                .onDisappear { delegate.windowClosed() }
        }
        .windowToolbarStyle(.unified(showsTitle: false))
        .windowResizability(.contentSize)
        .defaultLaunchBehavior(delegate.showSetup ? .presented : .suppressed)
        .restorationBehavior(.disabled)
        .commandsRemoved()
    }
}
