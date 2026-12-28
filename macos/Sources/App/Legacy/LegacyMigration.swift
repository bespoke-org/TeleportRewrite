import AppKit
import DaemonClient
import Observation

// Keep the original snapshot intact. Retrying an interrupted import must not replace a
// nickname or turn cached subscription members into separate standalone portals.
enum LegacyImport {
    enum Entry {
        case portal(LegacySnapshot.Portal)
        case subscription(LegacySnapshot.Subscription)
    }

    struct Summary: Equatable {
        var added = 0
        var existing = 0
        var skipped = 0
        var warnings = 0
        var complete: Bool { skipped == 0 && warnings == 0 }
    }

    static func run(
        _ snapshot: LegacySnapshot,
        check: () async throws -> Void,
        save: (Entry) async throws -> (new: Bool, warning: Bool)
    ) async throws -> Summary {
        var result = Summary(skipped: snapshot.skipped)
        let entries =
            snapshot.portals.map(Entry.portal) + snapshot.subscriptions.map(Entry.subscription)
        for entry in entries {
            try Task.checkCancellation()
            try await check()
            do {
                let saved = try await save(entry)
                if saved.new { result.added += 1 } else { result.existing += 1 }
                if saved.warning { result.warnings += 1 }
            } catch DaemonProtocolError.invalidLength {
                result.skipped += 1
            } catch is DaemonFailure {
                // The daemon's diagnostic may include provider details.
                result.skipped += 1
            }
        }
        try Task.checkCancellation()
        try await check()
        return result
    }
}

@Observable
final class LegacyMigration {
    private static let offered = "offeredOriginalTeleportImport"
    private static let imported = "importedOriginalTeleportPortals"
    private(set) var hasSnapshot: Bool
    private(set) var hasHelper: Bool
    private(set) var running = false
    var available: Bool { hasSnapshot || hasHelper }
    private let defaults: UserDefaults
    var shouldOffer: Bool { available && !defaults.bool(forKey: Self.offered) }
    @ObservationIgnored private var stopping = false

    convenience init?() {
        guard AppUpdates.installed, ProcessInfo.processInfo.environment["TP_SOCKET"] == nil else {
            return nil
        }
        self.init(
            snapshot: LegacySnapshot.detected, helper: LegacyHelper.installed, defaults: .standard)
    }

    init?(snapshot: Bool, helper: Bool, defaults: UserDefaults) {
        self.defaults = defaults
        hasSnapshot = snapshot && !defaults.bool(forKey: Self.imported)
        hasHelper = helper
        if !available { return nil }
    }

    func markOffered() { defaults.set(true, forKey: Self.offered) }

    func finishImport() {
        defaults.set(true, forKey: Self.imported)
        hasSnapshot = false
    }

    func start(_ model: ConnectionModel, helperOnly: Bool = false) {
        guard available, !running, !model.preparingUpdate else { return }
        running = true
        model.cancelLaunchConnection()
        stopping = false
        Task {
            defer { running = false }
            await present(model, importPortals: hasSnapshot && !helperOnly)
        }
    }

    private func present(_ model: ConnectionModel, importPortals: Bool) async {
        markOffered()
        let retry = "Try again in Settings → Portals."
        do {
            if importPortals {
                guard
                    ask(
                        "Import from the original Teleport?",
                        "Teleport uses Keychain to read your old portals, downloads subscriptions again and tests servers even while disconnected. New copies are stored unencrypted in your account. Originals stay intact. No settings or connections will change.",
                        action: "Import")
                else { return }
            }
            guard
                case .managed(let path) = try DaemonEndpoint(
                    environment: ProcessInfo.processInfo.environment)
            else { return }
            let client = DaemonClient(path: path, clientVersion: AppUpdates.version)
            func check() async throws {
                if stopping { throw CancellationError() }
                guard !model.preparingUpdate, model.pendingChange == nil,
                    !model.services.isSettingUpHelper, !model.savingProtection,
                    !model.portals.routing.saving
                else { throw UpdateError.busy }
                let state = try await client.updateStatus(
                    daemon: Bundle.main.bundleURL.appending(path: "Contents/Resources/tp-daemon"))
                if stopping { throw CancellationError() }
                guard state.stage == .disconnected,
                    state.killSwitch == nil || state.killSwitch == .enabled
                else { throw UpdateError.disconnect }
            }
            var summary = ""
            if importPortals {
                try await check()
                try await Self.requireIdle()
                let source = try await LegacySnapshot.load()
                try await Self.requireIdle()
                let progress = showProgress()
                let result: LegacyImport.Summary
                do {
                    defer {
                        progress.window.orderOut(nil)
                        // A stopped import may already have saved some items.
                        model.portalsChanged()
                        Task { await model.portals.load() }
                    }
                    result = try await LegacyImport.run(source, check: check) { entry in
                        switch entry {
                        case .portal(let portal):
                            let reply = try await client.importLegacyPortal(portal.link)
                            if let id = reply.ids.first, reply.ids.count == 1, !portal.name.isEmpty,
                                model.portals.names[Destination.nameKey(id)] == nil
                            {
                                model.portals.rename(Destination.nameKey(id), to: portal.name)
                            }
                            return (!reply.ids.isEmpty, reply.hasWarning)
                        case .subscription(let subscription):
                            let reply = try await client.importSubscriptionIfMissing(
                                subscription.url)
                            if let id = reply.id, !subscription.name.isEmpty {
                                model.portals.rename(
                                    PortalSubscription.nameKey(id), to: subscription.name)
                            }
                            return (reply.id != nil, reply.hasWarning)
                        }
                    }
                }
                summary =
                    "Portals and subscriptions: \(result.added) added, \(result.existing) already here."
                guard result.complete else {
                    ask(
                        "Some items need attention",
                        "\(summary) Skipped: \(result.skipped). Partial imports: \(result.warnings). Check the original app for unsupported items. Refresh incomplete subscriptions before retrying. \(retry)"
                    )
                    return
                }
                finishImport()
            }
            if hasHelper {
                let message =
                    (summary.isEmpty ? "" : summary + "\n\n")
                    + "The original Teleport uses a different network helper. Removing it requires administrator approval. The old app would need to reinstall it for VPN use."
                guard ask("Remove the old network helper?", message, action: "Remove Helper") else {
                    return
                }
                let lock = try UpdateTransaction().lockForMigration()
                defer { try? lock.close() }
                try await check()
                try await Self.requireIdle()
                try await LegacyHelper.remove()
                hasHelper = false
                summary = "The original network helper was removed."
            }
            ask("Setup complete", summary)
        } catch is CancellationError {
            ask("Setup stopped", "Items already added are kept. \(retry)")
        } catch {
            let detail: String
            switch error {
            case LegacyHelper.Failure.partial:
                ask(
                    "Helper removal interrupted",
                    "The original network helper may have stopped. Reinstall it from the original app before using that app again. Your portals are unchanged."
                )
                return
            case let e as LegacyHelper.Failure: detail = e.localizedDescription
            case let e as LegacySnapshot.Failure: detail = e.localizedDescription
            case UpdateError.disconnect:
                detail = "Disconnect and finish any network recovery first."
            default:
                detail =
                    "Check that Teleport’s background service is running. Your originals are unchanged."
            }
            ask("Couldn’t finish setup", "\(detail) \(retry)")
        }
    }

    @concurrent private static func requireIdle() async throws {
        try InstalledServices.checkRecovery()
        try LegacyHelper.requireIdle()
    }

    @discardableResult
    private func ask(_ title: String, _ detail: String, action: String? = nil) -> Bool {
        NSApp.activate()
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = detail
        alert.addButton(withTitle: action ?? "OK")
        if action != nil { alert.addButton(withTitle: "Not Now").keyEquivalent = "\u{1b}" }
        return alert.runModal() == .alertFirstButtonReturn
    }

    private func showProgress() -> NSAlert {
        let alert = NSAlert()
        alert.messageText = "Importing portals and subscriptions…"
        alert.informativeText = "If you stop, you can resume in Settings → Portals."
        let button = alert.addButton(withTitle: "Stop")
        button.target = self
        button.action = #selector(stop(_:))
        alert.layout()
        alert.window.center()
        alert.window.makeKeyAndOrderFront(nil)
        return alert
    }

    // A daemon write can finish after the socket closes. Wait for its reply and save
    // the alias before stopping, instead of cancelling an in-flight request.
    @objc private func stop(_ sender: NSButton) {
        stopping = true
        sender.isEnabled = false
        sender.title = "Stopping…"
    }
}
