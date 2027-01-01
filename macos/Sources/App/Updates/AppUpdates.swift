import AppKit
import Observation
import ServiceManagement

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
            guard let driver, driver.model.preparingUpdate, driver.phase != .relaunch else {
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
        var retried = false
        while true {
            do {
                let recovered = try await update.recover(
                    maintenance || !installed ? .maintenance : .normal)
                // Another launch may have cleared the receipt while the alert was open.
                return recovered || retried
            } catch let error as UpdateError {
                switch try recoveryChoice(for: error) {
                case .retry: retried = true
                case .discard:
                    try update.clearReceipt()
                    return true
                case .quit: throw CancellationError()
                }
            }
        }
    }

    private enum RecoveryChoice { case retry, quit, discard }

    private static func recoveryChoice(for error: UpdateError) throws -> RecoveryChoice {
        guard error == .approval || error == .incomplete || error == .damaged else { throw error }
        NSApplication.shared.activate()
        if error != .damaged {
            let alert = NSAlert()
            if error == .approval {
                alert.messageText = "Allow background activity"
                alert.informativeText =
                    "To finish updating, turn on Teleport under Background App Activity in Login Items."
                let button = alert.addButton(withTitle: "Open Login Items")
                button.target = self
                button.action = #selector(openLoginItems(_:))
            } else {
                alert.messageText = "Teleport couldn’t restart its background services"
                alert.informativeText =
                    "Some background services aren’t responding. Try again now or the next time you open Teleport."
                alert.addButton(withTitle: "Try Again")
            }
            alert.addButton(withTitle: "Not Now").keyEquivalent = "\u{1b}"
            switch alert.runModal() {
            case .alertFirstButtonReturn: return .retry
            case .alertSecondButtonReturn: break
            default: return .quit
            }
        }

        let alert = NSAlert()
        alert.messageText =
            error == .damaged ? "Teleport couldn’t read the update record" : "Finish setup later?"
        alert.informativeText =
            error == .damaged
            ? error.localizedDescription
            : "Quit to try again next time. Opening Teleport now cancels automatic repair. Some connections may not work."
        alert.addButton(withTitle: "Quit Teleport")
        alert.addButton(withTitle: "Open Without Repair")
        return alert.runModal() == .alertSecondButtonReturn ? .discard : .quit
    }

    @objc private static func openLoginItems(_ sender: NSButton) {
        // The modal alert stays above System Settings and otherwise hides the Teleport row.
        if let window = sender.window, let screen = window.screen {
            window.setFrameOrigin(NSPoint(x: screen.visibleFrame.minX + 16, y: window.frame.minY))
        }
        sender.title = "Check Again"
        sender.action = #selector(checkAgain(_:))
        SMAppService.openSystemSettingsLoginItems()
    }

    @objc private static func checkAgain(_ sender: NSButton) {
        NSApplication.shared.stopModal(withCode: .alertFirstButtonReturn)
    }

    static func report(_ message: String, button: String = "OK") {
        NSApplication.shared.activate()
        let alert = NSAlert()
        alert.messageText = "Teleport couldn’t complete the update"
        alert.informativeText = message
        alert.addButton(withTitle: button)
        alert.runModal()
    }
}

#if TP_ENABLE_SPARKLE
    // Sparkle can commit an extracted update on *any* quit. Stop the services before
    // authorizing the download, not in willInstallUpdate or a relaunch callback.
    final class UpdateDriver: SPUStandardUserDriver, SPUUpdaterDelegate {
        enum Phase {
            case downloading, installer, relaunch

            func canRestore(after error: Error?) -> Bool {
                if self == .downloading { return true }
                // A timeout can end the update cycle while the external installer is still
                // preparing a swap on quit. Only explicit pre-install failures are safe.
                guard self == .installer, let error = error as NSError?,
                    error.domain == SUSparkleErrorDomain, let raw = Int32(exactly: error.code),
                    let code = SUError(rawValue: raw)
                else { return false }
                switch code {
                case .installationCanceledError, .installationAuthorizeLaterError,
                    .unarchivingError:
                    return true
                case .installationError:
                    // Sparkle 2.11.1 wraps a rejected DMG as installation → installation → validation.
                    guard let archive = error.userInfo[NSUnderlyingErrorKey] as? NSError,
                        archive.domain == SUSparkleErrorDomain,
                        archive.code == SUError.installationError.rawValue,
                        let cause = archive.userInfo[NSUnderlyingErrorKey] as? NSError
                    else { return false }
                    return cause.domain == SUSparkleErrorDomain
                        && cause.code == SUError.validationError.rawValue
                default: return false
                }
            }
        }
        private(set) var phase = Phase.downloading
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

        override func showDownloadDidStartExtractingUpdate() {
            phase = .installer
            super.showDownloadDidStartExtractingUpdate()
        }

        override func showReadyToInstallAndRelaunch() async -> SPUUserUpdateChoice {
            guard transaction.prepared else { return .skip }
            let choice = await super.showReadyToInstallAndRelaunch()
            guard choice == .install, transaction.prepared else { return .skip }
            phase = .relaunch
            return .install
        }

        override func showUpdaterError(_ error: Error) async {
            // Sparkle waits for the modal alert to be dismissed before finishing the cycle.
            if transaction.prepared, phase == .installer, phase.canRestore(after: error) {
                await rollback()
            }
            await super.showUpdaterError(error)
        }

        func updater(
            _ updater: SPUUpdater, didFinishUpdateCycleFor updateCheck: SPUUpdateCheck,
            error: Error?
        ) {
            guard transaction.prepared else { return }
            guard phase.canRestore(after: error) else {
                AppUpdates.report(
                    "The installer may still replace Teleport when you quit. Services will stay paused. If Teleport doesn’t reopen, restart your Mac and open Teleport again.",
                    button: "Quit Teleport")
                phase = .relaunch
                NSApp.terminate(nil)
                return
            }
            Task { await rollback() }
        }

        private func rollback() async {
            phase = .downloading
            do { try await transaction.cancel() } catch {
                AppUpdates.report((error as? UpdateError ?? .recovery).localizedDescription)
            }
            model.resumeAfterUpdate()
        }
    }
#endif
