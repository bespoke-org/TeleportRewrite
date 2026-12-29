import Darwin
import Foundation
import OSLog
import ServiceManagement

nonisolated enum DaemonEndpoint: Equatable, Sendable {
    case external(String)
    case managed(String)

    init(environment: [String: String]) throws {
        if let socket = environment["TP_SOCKET"] {
            guard !socket.isEmpty else { throw EndpointError.emptyOverride }
            self = .external(socket)
            return
        }

        var path = [CChar](repeating: 0, count: Int(PATH_MAX))
        let length = confstr(_CS_DARWIN_USER_TEMP_DIR, &path, path.count)
        guard length > 1, length <= path.count else {
            throw EndpointError.missingTemporaryDirectory
        }
        let directory = URL(
            fileURLWithFileSystemRepresentation: path, isDirectory: true, relativeTo: nil)
        self = .managed(directory.appending(path: "dev.bespoke.teleport.sock").path)
    }

    private enum EndpointError: LocalizedError {
        case emptyOverride, missingTemporaryDirectory

        var errorDescription: String? {
            switch self {
            case .emptyOverride:
                "TP_SOCKET is empty. Set it to the daemon’s socket path and reopen Teleport."
            case .missingTemporaryDirectory:
                "macOS could not locate your temporary directory. Reopen Teleport to try again."
            }
        }
    }
}

nonisolated enum AgentState: Equatable, Sendable {
    case enabled
    case requiresApproval
    case failed

    static func failure(_ message: String) -> Self {
        Logger(subsystem: "dev.bespoke.teleport", category: "services").error("\(message)")
        return .failed
    }
}

nonisolated protocol DaemonService: Sendable {
    func inspect() async -> AgentState?
    func check(retry: Bool) async -> AgentState
}

nonisolated protocol UserAgent: DaemonService {
    func reregister() async -> AgentState
}

actor BundledService: UserAgent {
    enum Role: Sendable { case userAgent, networkHelper }

    private let service: SMAppService
    private var registration: AgentRegistration

    init(_ role: Role, forUpdate: Bool = false) {
        registration = AgentRegistration(forUpdate: forUpdate)
        service =
            switch role {
            case .userAgent: .agent(plistName: "dev.bespoke.teleport.daemon.plist")
            case .networkHelper: .daemon(plistName: "dev.bespoke.teleport.helper.plist")
            }
    }

    var canRetryMissingRegistration: Bool {
        let status = service.status
        let state = registration.inspect(status)
        return status == .notRegistered && state != .requiresApproval
    }

    func unregister() async throws {
        // macOS can return EPERM when unregistering a helper that was never set up.
        let status = service.status
        if status == .notRegistered || status == .notFound { return }
        try await service.unregister()
    }

    /// Repair a stale launchd job after the app moves or its development signature changes.
    func reregister() async -> AgentState {
        if service.status == .enabled {
            do { try await service.unregister() } catch {
                return .failure(error.localizedDescription)
            }
        }
        return check(retry: true)
    }

    func check(retry: Bool = false) -> AgentState {
        registration.check(
            retry: retry, status: { service.status },
            register: {
                try Self.requirePreviousServicesRemoved()
                try service.register()
            })
    }

    // SMAppService only reports this bundle's registrations. A development
    // build can also be opened directly, without the installer’s checks.
    static func requirePreviousServicesRemoved(status: (String) throws -> Int32 = jobStatus) throws
    {
        for job in [
            "gui/\(getuid())/dev.bespoke.teleport.daemon", "system/dev.bespoke.teleport.helper",
        ] {
            // launchctl: 113 = service not found. Don't assume other failures mean absent.
            guard try status(job) == 113 else { throw PreviousServices() }
        }
    }

    static func jobStatus(_ job: String) throws -> Int32 {
        try launchctl(["print", job])
    }

    static func launchctl(_ arguments: [String], output: Pipe? = nil) throws -> Int32 {
        let process = Process()
        process.executableURL = URL(filePath: "/bin/launchctl")
        process.arguments = arguments
        process.standardOutput = output ?? FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        let finished = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in finished.signal() }
        try process.run()
        guard finished.wait(timeout: .now() + 3) == .success else {
            process.terminate()
            throw POSIXError(.ETIMEDOUT)
        }
        guard process.terminationReason == .exit else { throw POSIXError(.EIO) }
        return process.terminationStatus
    }

    private struct PreviousServices: LocalizedError {
        var errorDescription: String? {
            "Check that the previous Teleport services were uninstalled before registering new ones."
        }
    }

    func inspect() -> AgentState? {
        registration.inspect(service.status)
    }
}

// Read the OS decision on every check. Register only on the initial check or an explicit retry.
nonisolated struct AgentRegistration {
    private var checked = false
    private var registrationIssue: AgentState?

    private let forUpdate: Bool

    init(forUpdate: Bool = false) {
        self.forUpdate = forUpdate
    }

    // Inspecting the helper must not register it.
    mutating func inspect(_ status: SMAppService.Status) -> AgentState? {
        switch status {
        case .enabled:
            registrationIssue = nil
            return .enabled
        case .requiresApproval:
            // A job can disappear as macOS applies a new signature. Preserve the denial for
            // update recovery only; ordinary registration polls must notice unregistration.
            if forUpdate { registrationIssue = .requiresApproval }
            return .requiresApproval
        case .notRegistered, .notFound:
            return registrationIssue
        @unknown default:
            return .failure("macOS reported an unknown background service status.")
        }
    }

    mutating func check(retry: Bool, status: () -> SMAppService.Status, register: () throws -> Void)
        -> AgentState
    {
        var current = status()
        // A bundled agent can report .notFound before its first successful registration.
        if current == .notRegistered || current == .notFound, !checked || retry {
            registrationIssue = nil
            do {
                try register()
            } catch {
                let error = error as NSError
                if error.domain == SMAppServiceErrorDomain, error.code == kSMErrorLaunchDeniedByUser
                {
                    registrationIssue = .requiresApproval
                } else {
                    registrationIssue = .failure(error.localizedDescription)
                }
            }
            current = status()
        }
        checked = true

        if let state = inspect(current) { return state }
        if current == .notFound {
            return .failure(
                """
                macOS could not find the bundled background service. \
                Reinstall Teleport and try again.
                """
            )
        }
        return .failure("Teleport’s background service is not registered.")
    }
}
