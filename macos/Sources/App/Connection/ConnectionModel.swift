import DaemonClient
import Foundation
import Observation

@Observable
final class ConnectionModel {
    private(set) var status = DaemonStatus.checking
    private var command = ConnectionCommand.idle
    private(set) var lastMessage: ConnectionMessage?
    let services: BackgroundServices
    let portals: PortalStore
    let destinations: DestinationStore
    private let client: DaemonClient?
    private let confirmationTimeout: Duration
    @ObservationIgnored private var observation: Task<Void, Never>?
    @ObservationIgnored private var changeRequest: Task<Void, Never>?
    @ObservationIgnored private var reloadAfterSave = false

    private(set) var killSwitch: KillSwitch?
    private(set) var savingProtection = false
    var protectionError = false

    var blocking: Bool { killSwitch == .armed && !status.isVPNConnected && status.isAvailable }
    var protectionUnconfirmed: Bool {
        killSwitch == .unknown || (killSwitch == .armed && !status.isAvailable)
    }
    var protectionWarning: Bool { blocking || protectionUnconfirmed }
    var canChangeProtection: Bool {
        !preparingUpdate && status.stage == .disconnected && !protectionWarning
            && pendingChange == nil
            && !savingProtection
            && (catalog.list ?? portals.list)?.capabilities.contains(.killSwitch) == true
    }

    func setKillSwitch(_ enabled: Bool) {
        guard let client, canChangeProtection, enabled != (killSwitch != nil) else { return }
        savingProtection = true
        Task {
            defer { savingProtection = false }
            do { try await client.setKillSwitch(enabled) } catch { protectionError = true }
            startObservation(refresh: true)
        }
    }

    var canReleaseProtection: Bool {
        protectionWarning && status.isAvailable && (pendingChange == nil || canCancelConnection)
    }

    func retryProtectedConnection() {
        guard protectionWarning, case .connect(let id) = powerAction else { return }
        submit(.connect(id))
    }

    func allowDirectTraffic() {
        guard canReleaseProtection else { return }
        submit(.disconnect)
    }

    var catalog: DestinationCatalog { destinations.catalog }
    var pendingChange: ConnectionChange? { command.change }
    var canCancelConnection: Bool {
        pendingChange?.canCancel(in: status)
            ?? (status.stage == .connecting || status.isRecoveringVPN)
    }

    convenience init(allowAutoConnect: Bool = true) {
        let connectOnLaunch =
            allowAutoConnect && UserDefaults.standard.bool(forKey: "connectOnLaunch")
        let version =
            Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
            ?? "development"
        do {
            switch try DaemonEndpoint(environment: ProcessInfo.processInfo.environment) {
            case .external(let path):
                self.init(
                    client: DaemonClient(path: path, clientVersion: version),
                    connectOnLaunch: connectOnLaunch)
            case .managed(let path):
                self.init(
                    client: DaemonClient(path: path, clientVersion: version),
                    agent: BundledService(.userAgent), helper: BundledService(.networkHelper),
                    connectOnLaunch: connectOnLaunch)
            }
        } catch {
            self.init(client: nil, failure: .failure(error.localizedDescription))
            status = .unavailable
        }
    }

    init(
        client: DaemonClient?, agent: (any UserAgent)? = nil, helper: (any DaemonService)? = nil,
        connectOnLaunch: Bool = false, defaults: UserDefaults = .standard,
        confirmationTimeout: Duration = .seconds(30), failure: AgentState? = nil
    ) {
        self.client = client
        portals = PortalStore(client: client, defaults: defaults)
        destinations = DestinationStore(client: client)
        services = BackgroundServices(agent: agent, helper: helper, failure: failure)
        self.confirmationTimeout = confirmationTimeout
        portals.onChange = { [weak self] in self?.portalsChanged() }
        if connectOnLaunch {
            destinations.onInitialLoad = { [weak self] in
                guard let self else { return }
                if case .connect(let id) = powerAction {
                    submit(.connect(id))
                } else if case .failed = catalog {
                    lastMessage = .text("Couldn’t connect on launch. Try connecting again.")
                }
            }
        }
        if agent == nil { startObservation() } else { watchRegistration() }
    }

    private(set) var preparingUpdate = false

    func pauseForUpdate() async throws -> DaemonClient {
        guard !preparingUpdate, let client, services.agentState == .enabled,
            !services.isRestartingAgent, !services.isSettingUpHelper,
            !savingProtection, pendingChange == nil, !portals.busy, !portals.routing.saving
        else { throw UpdateError.busy }
        guard status.stage == .disconnected, !protectionWarning else {
            throw UpdateError.disconnect
        }
        preparingUpdate = true
        cancelLaunchConnection()
        stopObservation()
        await services.pauseRegistrationChecks()
        return client
    }

    func resumeAfterUpdate() {
        preparingUpdate = false
        watchRegistration()
    }

    func cancelLaunchConnection() { destinations.onInitialLoad = nil }

    func retryRegistration() { watchRegistration(.retry) }

    var canRecoverAgent: Bool {
        services.agentState == .enabled && status == .unavailable && !services.isRestartingAgent
    }

    func retryStatus() {
        guard canRecoverAgent else { return }
        startObservation(refresh: true)
    }

    func restartAgent() {
        guard canRecoverAgent else { return }
        stopObservation()
        watchRegistration(.restart)
    }

    private func stopObservation() {
        observation?.cancel()
        observation = nil
    }

    private func watchRegistration(_ action: BackgroundServices.RegistrationAction = .check) {
        guard !preparingUpdate else { return }
        services.watchRegistration(action) { [weak self] state in
            if state == .enabled {
                self?.startObservation()
            } else {
                self?.stopObservation()
                self?.receive(.unavailable)
            }
        }
    }

    // Replace the subscription and its initial snapshot together. Retain the displayed
    // state during refresh and ignore any callbacks from the cancelled connection.
    private func startObservation(refresh: Bool = false) {
        guard !preparingUpdate else { return }
        if refresh { stopObservation() }
        guard observation == nil, let client else { return }
        if !status.isAvailable { receive(.checking) }
        observation = Task { [weak self] in
            await client.observe { @MainActor [weak self] status in
                guard !Task.isCancelled else { return }
                self?.receive(status)
            } onDatapathWarning: { @MainActor [weak self] in
                guard !Task.isCancelled else { return }
                self?.portals.routing.datapathWarnings += 1
            }
        }
    }

    private func receive(_ update: DaemonStatus) {
        let previous = status
        if update != previous { status = update }
        switch update {
        case .reported(let snapshot):
            // An existing session takes precedence, even if it ends before the catalog arrives.
            killSwitch = snapshot.killSwitch
            if snapshot.stage != .disconnected || protectionWarning { cancelLaunchConnection() }
            if update != previous {
                handleStateChange(snapshot, previousStage: previous.stage)
            } else if case .checkingSuccess = command,
                snapshot.lastError?.isConnectionInterrupted == true
            {
                // A tunnel can exit before the command reply. A matching recheck
                // confirms the interruption even though the observer saw it first.
                handleStateChange(snapshot, previousStage: previous.stage)
            }
            reconcile(from: previous.stage)
        case .unavailable where update != previous:
            // The observation socket reconnects independently of command delivery.
            switch command {
            case .preparingHelper, .submitting(.save):
                if let pendingChange { finishChange(error: .unconfirmed(pendingChange)) }
            default:
                if pendingChange != nil, lastMessage != .cancellationUnconfirmed {
                    lastMessage = nil
                }
            }
            // Revoking consent can close the daemon socket before the next registration check.
            if services.agentState == .enabled { watchRegistration() }
        default: break
        }
        destinations.receive(update, previous: previous, change: pendingChange)
    }

    private func handleStateChange(_ snapshot: ConnectionSnapshot, previousStage: ConnectionStage?)
    {
        // Until Connect is sent, a failure in a disconnected snapshot belongs to another intent.
        if command.isPreparingHelper {
            if snapshot.stage != .disconnected {
                finishChange(error: .text("The connection changed while waiting for permission."))
            }
            return
        }
        // The command socket owns the outcome until its reply is lost or times out.
        switch command {
        case .submitting(.save): break
        case .submitting: return
        default: break
        }
        let failure = snapshot.stage == .disconnected ? snapshot.lastError : nil
        if failure?.isConnectionInterrupted == true {
            finishChange(error: .text("The connection ended unexpectedly."))
            return
        }
        guard let change = pendingChange else {
            if let failure {
                lastMessage = .failure(for: nil, failure, managedHelper: services.hasManagedHelper)
            } else if previousStage != snapshot.stage || snapshot.stage == .disconnected {
                lastMessage = nil
            }
            return
        }

        switch change {
        case .save where snapshot.stage != .disconnected:
            finishChange(error: .text("The connection changed before the destination was saved."))
        case .connect(let target), .switchTo(let target):
            if let failure {
                finishChange(
                    error: .failure(for: change, failure, managedHelper: services.hasManagedHelper))
            } else if snapshot.stage == .connected, !snapshot.isVPNConnected {
                finishChange(
                    error: .text("Disconnect this session and reconnect to start the VPN."))
            } else if previousStage == .connecting, snapshot.stage == .connected,
                snapshot.nodeID != target
            {
                finishChange(error: .text("Connected to a different destination."))
            }
        default: break
        }
    }

    var awaitingHelperApproval: Bool {
        command.isPreparingHelper && services.helperState == .requiresApproval
    }

    var awaitingBackgroundApproval: Bool {
        awaitingHelperApproval || services.agentState == .requiresApproval
    }

    var powerAction: ConnectionChange? {
        if preparingUpdate || savingProtection { return nil }
        if canCancelConnection { return .disconnect }
        guard pendingChange == nil else { return nil }
        switch status.stage {
        case .connected: return .disconnect
        case .disconnected:
            guard case .loaded(let list) = catalog, let id = list.validSavedNodeID else {
                return nil
            }
            return .connect(id)
        default: return nil
        }
    }

    func toggleConnection() {
        guard let action = powerAction else { return }
        submit(action)
    }

    func chooseDestination(_ id: String) {
        guard case .loaded(let list) = catalog, let change = list.change(to: id, status: status)
        else { return }
        submit(change)
    }

    private func submit(_ change: ConnectionChange) {
        guard let client, !preparingUpdate else { return }
        let original = pendingChange
        if original != nil {
            guard change == .disconnect, canCancelConnection else { return }
            changeRequest?.cancel()
        }
        lastMessage = nil
        if case .connect(let target) = change, services.hasManagedHelper {
            command = .preparingHelper(target)
        } else {
            command = .submitting(change)
        }
        changeRequest = Task { [weak self, services, confirmationTimeout] in
            do {
                try Task.checkCancellation()
                if case .preparingHelper(let target) = self?.command {
                    let preparation = try await services.prepareHelper()
                    try Task.checkCancellation()
                    if preparation == .approvedAfterWait {
                        // Approval can take minutes. Don't overwrite a newer selection.
                        let list = try? await client.destinationList()
                        try Task.checkCancellation()
                        guard list?.validSavedNodeID == target else {
                            self?.finishChange(
                                error: .text("Check your destination and try connecting again."))
                            self?.destinations.refresh()
                            return
                        }
                    }
                    guard let self else { return }
                    guard preparation != .unavailable else {
                        return finishChange(error: .helperUnavailable)
                    }
                    command = .submitting(change)
                }
                let result = try await client.submit(change, timeout: confirmationTimeout)
                guard !Task.isCancelled, let self else { return }
                if case .save(let target) = change {
                    destinations.saved(target)
                } else if let result, change.isConfirmed(by: .reported(result)) {
                    // An observer can already have a newer state. Never overwrite it with
                    // a command snapshot, even when the snapshot confirms this change.
                    if !change.isConfirmed(by: status) { return recheck(.checkingSuccess(change)) }
                } else if let result, result.stage == .connected, !result.isVPNConnected {
                    return finishChange(
                        error: .text("Disconnect this session and reconnect to start the VPN."))
                } else {
                    return finishChange(error: .unconfirmed(change))
                }
                finishChange()
            } catch {
                guard !Task.isCancelled else { return }
                if let original {
                    self?.recheck(.failedCancel(original))
                } else {
                    self?.submissionFailed(change, error)
                }
            }
        }
    }

    private func submissionFailed(_ change: ConnectionChange, _ error: Error) {
        if let failure = error as? DaemonFailure {
            let message = ConnectionMessage.failure(
                for: change, failure, managedHelper: services.hasManagedHelper)
            finishChange(error: message)
        } else if case .save = change {
            // Only settings can confirm a save.
            finishChange(error: .unconfirmed(change))
        } else if case DaemonProtocolError.timeout = error {
            recheck(.timedOut(change))
            return
        } else {
            recheck(.checking(change))
            return
        }
        destinations.refresh()
    }

    private func waitForConfirmation(_ change: ConnectionChange, message: ConnectionMessage? = nil)
    {
        command = .confirming(change)
        if lastMessage != .cancellationUnconfirmed { lastMessage = message }
        changeRequest?.cancel()
        changeRequest = Task { [weak self, confirmationTimeout] in
            do {
                try await Task.sleep(for: confirmationTimeout, tolerance: .zero)
            } catch {
                return
            }
            guard !Task.isCancelled, let self else { return }
            recheck(.timedOut(change))
        }
    }

    private func recheck(_ pending: ConnectionCommand) {
        changeRequest?.cancel()
        command = pending
        if status.isAvailable { startObservation(refresh: true) }
    }

    private func reconcile(from previous: ConnectionStage?) {
        let stage = status.stage
        guard let change = pendingChange, !command.isPreparingHelper else { return }
        // A live state event can arrive before the reply on the command socket.
        if case .submitting = command { return }
        if case .failedCancel(let original) = command {
            if original.canCancel(in: status) {
                return waitForConfirmation(original, message: .cancellationUnconfirmed)
            }
            if stage == .connected { return finishChange(error: .cancellationUnconfirmed) }
        }
        if change.isConfirmed(by: status) {
            // Success of the original command can mean the user's Cancel did not take effect.
            return finishChange(error: lastMessage == .cancellationUnconfirmed ? lastMessage : nil)
        }
        // Failure cleanup and a replacement startup each get a fresh deadline.
        if previous == .connecting && stage == .disconnecting
            || previous == .disconnecting && stage == .connecting && change != .disconnect
        {
            return waitForConfirmation(change)
        }
        if case .confirming = command {
            if case .switchTo = change, stage == .disconnected {
                // A queued event can belong to an earlier session.
                return recheck(.checking(change))
            }
            return
        }
        if stage == .disconnecting || stage == .connecting && change != .disconnect {
            guard case .timedOut = command else { return waitForConfirmation(change) }
            let message =
                stage == .disconnecting
                ? "This is taking longer than usual. Teleport is still disconnecting."
                : "Connecting is taking longer than usual. You can wait or cancel."
            return waitForConfirmation(change, message: .text(message))
        }
        if stage == .disconnected, lastMessage == .cancellationUnconfirmed {
            return finishChange()
        }
        finishChange(error: .unconfirmed(change))
    }

    func cancelHelperApproval() {
        if awaitingHelperApproval { finishChange() }
    }

    private func finishChange(error: ConnectionMessage? = nil) {
        changeRequest?.cancel()
        changeRequest = nil
        command = .idle
        lastMessage = error
        if reloadAfterSave {
            reloadAfterSave = false
            destinations.refresh()
        }
    }

    func dismissMessage() { lastMessage = nil }

    func panelOpened() {
        guard !preparingUpdate else { return }
        watchRegistration()
        destinations.open(status: status)
        if status.isAvailable { startObservation(refresh: true) }
    }

    func panelClosed() { destinations.close() }

    func refreshSubscription(_ id: String) async {
        guard !portals.busy, id != "local" else { return }
        destinations.notice = nil
        portals.notice = nil
        let refreshed = await portals.update(.refreshSubscription(id))
        if !refreshed || portals.notice != nil {
            destinations.notice = portals.notice ?? "Couldn’t refresh the subscription."
            portals.notice = nil
        }
    }

    func portalsChanged() {
        if case .save = pendingChange {
            reloadAfterSave = true
        } else {
            destinations.refresh()
        }
    }

    isolated deinit {
        changeRequest?.cancel()
        observation?.cancel()
    }
}
