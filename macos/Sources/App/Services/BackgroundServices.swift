import Observation

@Observable
final class BackgroundServices {
    enum RegistrationAction { case check, retry, restart }

    private let agent: (any UserAgent)?
    private let helper: (any DaemonService)?
    private(set) var agentState: AgentState?
    private(set) var helperState: AgentState?
    private(set) var hasInspectedHelper = false
    private(set) var isRestartingAgent = false
    private var helperSetup: Task<AgentState, Never>?
    @ObservationIgnored private var serviceChecks: Task<Void, Never>?

    init(agent: (any UserAgent)?, helper: (any DaemonService)?, failure: AgentState? = nil) {
        self.agent = agent
        self.helper = helper
        agentState = failure
    }

    var canRetryRegistration: Bool { agent != nil }
    var hasManagedHelper: Bool { helper != nil }
    var isSettingUpHelper: Bool { helperSetup != nil }

    func watchRegistration(_ action: RegistrationAction, onChange: @escaping (AgentState) -> Void) {
        guard let agent, !isRestartingAgent else { return }
        serviceChecks?.cancel()
        isRestartingAgent = action == .restart
        serviceChecks = Task { [weak self] in
            guard !Task.isCancelled else { return }
            var state =
                action == .restart
                ? await agent.restartUserAgent() : await agent.check(retry: action == .retry)
            while !Task.isCancelled {
                self?.isRestartingAgent = false
                self?.agentState = state
                onChange(state)
                guard state == .requiresApproval else { return }
                do { try await Task.sleep(for: .seconds(3)) } catch { return }
                state = await agent.check(retry: false)
            }
        }
    }

    func refreshHelperStatus() async {
        guard let helper, helperSetup == nil else { return }
        let previous = helperState
        let state = await helper.inspect()
        guard !Task.isCancelled, helperSetup == nil, helperState == previous else { return }
        hasInspectedHelper = true
        helperState = state
    }

    func setUpHelper() {
        if let helper { _ = register(helper) }
    }

    private func register(_ helper: any DaemonService) -> Task<AgentState, Never> {
        if let helperSetup { return helperSetup }
        let task = Task { [weak self] in
            let state = await helper.check(retry: true)
            self?.hasInspectedHelper = true
            self?.helperState = state
            self?.helperSetup = nil
            return state
        }
        helperSetup = task
        return task
    }

    // The command owns this wait. Cancelling it must not cancel setup started in Settings.
    func prepareHelper() async throws -> Bool {
        guard let helper else { return true }
        var state = await register(helper).value
        while state == .requiresApproval {
            try await Task.sleep(for: .seconds(1))
            state = await helper.check(retry: false)
            try Task.checkCancellation()
            helperState = state
        }
        return state == .enabled
    }

    isolated deinit {
        helperSetup?.cancel()
        serviceChecks?.cancel()
    }
}
