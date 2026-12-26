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

    enum Availability { case manual, ready, failed }
    private(set) var availability = Availability.manual

    #if TP_ENABLE_SPARKLE
        @ObservationIgnored private var updater: SPUUpdater?
        @ObservationIgnored private var driver: UpdateDriver?
        var automatic = false {
            didSet { updater?.automaticallyChecksForUpdates = automatic }
        }

        func start(model: ConnectionModel) {
            guard Self.installed, ProcessInfo.processInfo.environment["TP_SOCKET"] == nil,
                updater == nil
            else { return }
            let driver = UpdateDriver(model: model)
            let updater = SPUUpdater(
                hostBundle: .main, applicationBundle: .main, userDriver: driver, delegate: driver)
            do {
                try updater.start()
                automatic = updater.automaticallyChecksForUpdates
                self.driver = driver
                self.updater = updater
                availability = .ready
            } catch { availability = .failed }
        }

        func check() {
            // During rollback only refocus an existing window. Don't start another session.
            guard let updater, updater.sessionInProgress || driver?.model.preparingUpdate != true
            else { return }
            updater.checkForUpdates()
        }

        func shouldTerminate() -> NSApplication.TerminateReply {
            guard let driver, driver.model.preparingUpdate, !driver.approvedRelaunch else {
                return .terminateNow
            }
            check()
            return .terminateCancel
        }
    #else
        var automatic = false
        func start(model: ConnectionModel) {}
        func check() {}
        func shouldTerminate() -> NSApplication.TerminateReply { .terminateNow }
    #endif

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
        let model: ConnectionModel
        private let transaction = UpdateTransaction()

        init(model: ConnectionModel) {
            self.model = model
            super.init(hostBundle: .main, delegate: nil)
        }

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
                guard choice == .install else { return reply(choice) }
                guard let self else { return reply(.dismiss) }
                Task { await self.prepare(reply: reply) }
            }
        }

        private func prepare(reply: (SPUUserUpdateChoice) -> Void) async {
            guard !model.preparingUpdate else { return reply(.dismiss) }
            do {
                try await model.pauseForUpdate()
                try await transaction.prepare()
                reply(.install)
            } catch {
                if model.preparingUpdate { model.resumeAfterUpdate() }
                reply(.dismiss)
                AppUpdates.report((error as? UpdateError ?? .unavailable).localizedDescription)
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
            guard transaction.prepared else { return }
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
