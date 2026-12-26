import AppKit
import Observation

#if TP_ENABLE_SPARKLE
    import Sparkle
#endif

@Observable
final class AppUpdates {
    nonisolated static let version =
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
        ?? "Development"
    static var installed: Bool {
        Bundle.main.bundleURL.path == "/Applications/Teleport.app"
            && Bundle.main.bundleURL.resolvingSymlinksInPath().path == "/Applications/Teleport.app"
    }

    private(set) var available = false
    private(set) var failedToStart = false
    var automatic = false {
        didSet {
            #if TP_ENABLE_SPARKLE
                updater?.automaticallyChecksForUpdates = automatic
            #endif
        }
    }
    #if TP_ENABLE_SPARKLE
        @ObservationIgnored private var updater: SPUUpdater?
        @ObservationIgnored private var driver: UpdateDriver?
    #endif

    func start(model: ConnectionModel) {
        #if TP_ENABLE_SPARKLE
            guard Self.installed, ProcessInfo.processInfo.environment["TP_SOCKET"] == nil,
                updater == nil
            else { return }
            let driver = UpdateDriver(hostBundle: .main, delegate: nil)
            driver.model = model
            let updater = SPUUpdater(
                hostBundle: .main, applicationBundle: .main, userDriver: driver, delegate: driver)
            do {
                try updater.start()
                automatic = updater.automaticallyChecksForUpdates
                self.driver = driver
                self.updater = updater
                available = true
            } catch {
                failedToStart = true
            }
        #endif
    }

    var approvedRelaunch: Bool {
        #if TP_ENABLE_SPARKLE
            driver?.approvedRelaunch == true
        #else
            false
        #endif
    }

    func showUpdate() {
        #if TP_ENABLE_SPARKLE
            guard let updater, updater.sessionInProgress else { return }
            updater.checkForUpdates()
        #endif
    }

    func check() {
        #if TP_ENABLE_SPARKLE
            updater?.checkForUpdates()
        #endif
    }

    static func recoverAtLaunch(maintenance: Bool) async throws -> Bool {
        let external = ProcessInfo.processInfo.environment["TP_SOCKET"] != nil
        if external && !maintenance { return false }
        let update = UpdateTransaction()
        do {
            return try await update.recover(maintenance: maintenance || !installed)
        } catch let error as UpdateError where error == .damaged || error == .incomplete {
            NSApplication.shared.activate()
            let alert = NSAlert()
            alert.messageText = "Teleport couldn’t restore all background services"
            alert.informativeText = error.localizedDescription
            alert.addButton(withTitle: "Quit")
            alert.addButton(withTitle: "Continue Without Retrying")
            guard alert.runModal() == .alertSecondButtonReturn else { throw CancellationError() }
            try update.clearReceipt()
            return true
        }
    }

    static func report(_ message: String) {
        NSApplication.shared.activate()
        let alert = NSAlert()
        alert.messageText = "Teleport couldn’t complete the update"
        alert.informativeText = message
        alert.runModal()
    }
}

#if TP_ENABLE_SPARKLE
    // Sparkle can commit an extracted update on *any* quit. Stop the services before
    // authorizing the download, not in willInstallUpdate or a relaunch callback.
    final class UpdateDriver: SPUStandardUserDriver, SPUUpdaterDelegate {
        private(set) var approvedRelaunch = false
        weak var model: ConnectionModel?
        private let transaction = UpdateTransaction()

        func updater(
            _ updater: SPUUpdater, shouldProceedWithUpdate item: SUAppcastItem,
            updateCheck: SPUUpdateCheck
        ) throws {
            guard
                Self.accepts(
                    file: item.fileURL, application: item.installationType == "application",
                    signed: item.signingValidationStatus == .succeeded, delta: item.isDeltaUpdate,
                    informationOnly: item.isInformationOnlyUpdate)
            else { throw UpdateError.unsupported }
        }

        static func accepts(
            file: URL?, application: Bool, signed: Bool, delta: Bool, informationOnly: Bool
        ) -> Bool {
            guard let file, file.scheme == "https", file.host?.isEmpty == false,
                file.user == nil, file.password == nil, file.pathExtension == "dmg"
            else { return false }
            return signed && application && !delta && !informationOnly
        }

        override func showUpdateFound(
            with item: SUAppcastItem, state: SPUUserUpdateState,
            reply: @escaping (SPUUserUpdateChoice) -> Void
        ) {
            guard state.stage != .installing else {
                reply(.skip)
                return
            }
            super.showUpdateFound(with: item, state: state) { [weak self] choice in
                guard choice == .install else {
                    reply(choice)
                    return
                }
                guard let self, let model, !model.preparingUpdate else {
                    reply(.dismiss)
                    return
                }
                Task { @MainActor in
                    do {
                        if let id = Bundle.main.bundleIdentifier,
                            NSRunningApplication.runningApplications(withBundleIdentifier: id)
                                .contains(where: { $0 != .current })
                        {
                            throw UpdateError.busy
                        }
                        try await model.pauseForUpdate()
                        try await transaction.prepare()
                        reply(.install)
                    } catch {
                        if model.preparingUpdate { model.resumeAfterUpdate() }
                        reply(.dismiss)
                        AppUpdates.report(
                            (error as? LocalizedError)?.errorDescription
                                ?? UpdateError.unavailable.localizedDescription)
                    }
                }
            }
        }

        override func showReadyToInstallAndRelaunch() async -> SPUUserUpdateChoice {
            guard transaction.prepared else { return .skip }
            let choice = await super.showReadyToInstallAndRelaunch()
            guard choice == .install, transaction.prepared else { return .skip }
            approvedRelaunch = true
            return .install
        }

        func updater(
            _ updater: SPUUpdater, didFinishUpdateCycleFor updateCheck: SPUUpdateCheck,
            error: Error?
        ) {
            // Success terminates this process. A cancelled download or failed check does not.
            guard transaction.prepared, let model else { return }
            approvedRelaunch = false
            Task {
                do { try await transaction.cancel() } catch {
                    AppUpdates.report(UpdateError.recovery.localizedDescription)
                }
                model.resumeAfterUpdate()
            }
        }
    }
#endif
