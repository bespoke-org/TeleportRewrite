import DaemonClient
import Foundation
import Observation

@Observable
final class ConnectionModel {
    private(set) var status = DaemonStatus.checking
    private(set) var catalog = DestinationCatalog.loading(nil)

    private(set) var pendingChange: ConnectionChange?
    private var lastMessage: ConnectionMessage?
    let services: BackgroundServices
    private var preparingHelper = false
    private let client: DaemonClient?
    private let confirmationTimeout: Duration
    @ObservationIgnored private var observation: Task<Void, Never>?
    @ObservationIgnored private var catalogRequest: Task<Void, Never>?
    @ObservationIgnored private var changeRequest: Task<Void, Never>?
    @ObservationIgnored private var commandAccepted = false
    @ObservationIgnored private var panelIsOpen = false

    convenience init() {
        let version =
            Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
            ?? "development"
        do {
            switch try DaemonEndpoint(environment: ProcessInfo.processInfo.environment) {
            case .external(let path):
                self.init(client: DaemonClient(path: path, clientVersion: version))
            case .managed(let path):
                self.init(
                    client: DaemonClient(path: path, clientVersion: version),
                    agent: BundledService(.userAgent), helper: BundledService(.networkHelper))
            }
        } catch {
            self.init(client: nil, failure: .failure(error.localizedDescription))
            status = .unavailable
        }
    }

    init(
        client: DaemonClient?, agent: (any UserAgent)? = nil, helper: (any DaemonService)? = nil,
        confirmationTimeout: Duration = .seconds(45), failure: AgentState? = nil
    ) {
        self.client = client
        services = BackgroundServices(agent: agent, helper: helper, failure: failure)
        self.confirmationTimeout = confirmationTimeout
        if agent == nil { startObservation() } else { watchRegistration() }
    }

    func retryRegistration() { watchRegistration(.retry) }

    var canRecoverAgent: Bool {
        services.agentState == .enabled && status == .unavailable && !services.isRestartingAgent
    }

    func retryStatus() {
        guard canRecoverAgent else { return }
        stopObservation()
        startObservation()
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
        services.watchRegistration(action) { [weak self] state in
            if state == .enabled {
                self?.startObservation()
            } else {
                self?.stopObservation()
                self?.receive(.unavailable)
            }
        }
    }

    private func startObservation() {
        guard observation == nil, let client else { return }
        receive(.checking)
        observation = Task { [weak self] in
            await client.observe(onErrorNotice: { @MainActor [weak self] failure in
                guard !Task.isCancelled, let self, !self.preparingHelper,
                    let change = self.pendingChange
                else { return }
                if case .save = change { return }
                self.finishChange(
                    error: .failure(
                        for: change, failure, managedHelper: self.services.hasManagedHelper))
            }) { @MainActor [weak self] status in
                guard !Task.isCancelled else { return }
                self?.receive(status)
            }
        }
    }

    private func receive(_ update: DaemonStatus) {
        guard update != status else { return }
        let previous = status
        status = update
        switch update {
        case .reported(let snapshot):
            receive(snapshot, previousStage: previous.stage)
        case .unavailable:
            if let pendingChange { finishChange(error: .unconfirmed(pendingChange)) }
            // Revoking consent can close the daemon socket before the next registration check.
            if services.agentState == .enabled { watchRegistration() }
        case .checking: break
        }
        let becameDisconnected = update.stage == .disconnected && previous.stage != .disconnected
        if update == .unavailable
            || (panelIsOpen && (previous.isAvailable != update.isAvailable || becameDisconnected))
        {
            refreshCatalog()
        }
    }

    private func receive(_ snapshot: ConnectionSnapshot, previousStage: ConnectionStage?) {
        // Until Connect is sent, a failure in a disconnected snapshot belongs to another intent.
        if preparingHelper {
            if snapshot.stage != .disconnected {
                finishChange(error: .text("The connection changed while waiting for permission."))
            }
            return
        }
        let failure = snapshot.stage == .disconnected ? snapshot.lastError : nil
        if failure?.isConnectionInterrupted == true {
            finishChange(error: .text("The connection ended unexpectedly."))
            return
        }
        guard let change = pendingChange else {
            // The snapshot can carry more detail than an earlier error notice.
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
        guard commandAccepted else { return }
        let cleanupFinished = previousStage == .disconnecting && snapshot.stage != .disconnecting
        confirm(change, startDeadline: cleanupFinished)
    }

    var awaitingHelperApproval: Bool {
        preparingHelper && services.helperState == .requiresApproval
    }

    var awaitingBackgroundApproval: Bool {
        awaitingHelperApproval || services.agentState == .requiresApproval
    }

    var connectionMessage: ConnectionMessage? {
        if awaitingBackgroundApproval { return .backgroundApproval }
        if case .failed = services.agentState, services.canRetryRegistration {
            return .retryAgentSetup
        }
        guard lastMessage == .helperUnavailable else { return lastMessage }
        switch services.helperState {
        case .requiresApproval: return .backgroundApproval
        case .failed: return .retryHelperSetup
        case nil where services.hasInspectedHelper: return .setUpHelper
        default: return .helperUnavailable
        }
    }

    var helperUpdateRequired: Bool {
        guard services.hasManagedHelper else { return false }
        if lastMessage == .updateHelper { return true }
        return status.stage == .disconnected
            && status.snapshot?.lastError?.isHelperVersionMismatch == true
    }

    var powerAction: ConnectionChange? {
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

    var statusTitle: String {
        if awaitingBackgroundApproval { return "Permission needed" }
        if case .failed = services.agentState {
            return services.canRetryRegistration
                ? "Setup incomplete" : "Couldn’t open the connection"
        }
        if services.isRestartingAgent { return "Resetting the connection…" }
        switch pendingChange {
        case .disconnect: return "Disconnecting…"
        case .connect: return "Connecting…"
        case .switchTo: return "Switching destination…"
        case .save, nil: break
        }
        switch status.stage {
        case nil: return "Checking connection…"
        case .disconnected: return "Disconnected"
        case .connecting: return "Connecting…"
        case .disconnecting: return "Disconnecting…"
        case .connected:
            if status.isVPNConnected { return "Connected" }
            return status.snapshot?.mode == .proxy ? "Proxy only" : "Unknown connection mode"
        }
    }

    func toggleConnection() {
        if let powerAction { submit(powerAction) }
    }

    func chooseDestination(_ id: String) {
        guard case .loaded(let list) = catalog, let change = list.change(to: id, status: status)
        else { return }
        submit(change)
    }

    private func submit(_ change: ConnectionChange) {
        guard pendingChange == nil, let client else { return }
        if case .save = change { catalogRequest?.cancel() }
        lastMessage = nil
        pendingChange = change
        if case .connect = change { preparingHelper = services.hasManagedHelper }
        changeRequest = Task { [weak self, services] in
            do {
                try Task.checkCancellation()
                if self?.preparingHelper == true {
                    let ready = try await services.prepareHelper()
                    try Task.checkCancellation()
                    guard let self else { return }
                    preparingHelper = false
                    guard ready else { return finishChange(error: .helperUnavailable) }
                }
                try await client.submit(change)
                guard !Task.isCancelled else { return }
                self?.accepted(change)
            } catch {
                guard !Task.isCancelled else { return }
                self?.submissionFailed(change, error)
            }
        }
    }

    private func submissionFailed(_ change: ConnectionChange, _ error: Error) {
        // A lost acknowledgement can arrive after cleanup has started.
        if change == .disconnect, status.stage == .disconnecting {
            confirm(change, startDeadline: true)
            return
        }
        let message = ConnectionMessage.failure(
            for: change, error as? DaemonFailure, managedHelper: services.hasManagedHelper)
        finishChange(error: change.isConfirmed(by: status) ? nil : message)
        if panelIsOpen { refreshCatalog() }
    }

    private func accepted(_ change: ConnectionChange) {
        if case .save(let target) = change {
            if var list = catalog.list {
                list.savedNodeID = target
                catalog = .loaded(list)
            }
            finishChange()
        } else {
            confirm(change, startDeadline: true)
        }
    }

    // The acknowledgement and the matching snapshot can arrive in either order.
    // A switch gets a fresh deadline when the old tunnel finishes disconnecting.
    private func confirm(_ change: ConnectionChange, startDeadline: Bool) {
        if change.isConfirmed(by: status) { return finishChange() }
        guard startDeadline else { return }
        commandAccepted = true
        lastMessage = nil
        changeRequest?.cancel()
        changeRequest = Task { [weak self, confirmationTimeout] in
            do { try await Task.sleep(for: confirmationTimeout) } catch { return }
            guard !Task.isCancelled, let self else { return }
            if status.stage == .disconnecting {
                lastMessage = .text(
                    "This is taking longer than usual. Teleport is still disconnecting.")
            } else {
                finishChange(error: .unconfirmed(change))
            }
        }
    }

    func cancelHelperApproval() {
        if awaitingHelperApproval { finishChange() }
    }

    private func finishChange(error: ConnectionMessage? = nil) {
        changeRequest?.cancel()
        changeRequest = nil
        preparingHelper = false
        commandAccepted = false
        pendingChange = nil
        lastMessage = error
    }

    func dismissMessage() { lastMessage = nil }

    func panelOpened() {
        panelIsOpen = true
        watchRegistration()
        refreshCatalog()
    }

    func panelClosed() {
        panelIsOpen = false
        catalogRequest?.cancel()
        catalogRequest = nil
        if status.isAvailable { catalog = .loading(catalog.list) }
    }

    private func refreshCatalog() {
        catalogRequest?.cancel()
        guard status.isAvailable, let client else {
            catalog = status == .checking ? .loading(nil) : .unavailable
            return
        }
        // Reopening the panel during a save must not overwrite the reply with older settings.
        if case .save = pendingChange { return }
        catalog = .loading(catalog.list)
        catalogRequest = Task { [weak self, client] in
            let result: DestinationCatalog
            do {
                result = .loaded(try await client.destinationList())
            } catch {
                result = .failed(self?.catalog.list)
            }
            guard !Task.isCancelled else { return }
            self?.catalog = result
        }
    }

    isolated deinit {
        changeRequest?.cancel()
        observation?.cancel()
        catalogRequest?.cancel()
    }
}

extension ConnectionChange {
    func isConfirmed(by status: DaemonStatus) -> Bool {
        switch self {
        case .connect(let id), .switchTo(let id): status.connectedVPNNodeID == id
        case .disconnect: status.stage == .disconnected
        case .save: false  // Confirmed by the settings reply.
        }
    }
}
