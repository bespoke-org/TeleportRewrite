import DaemonClient
import Darwin
import Foundation

nonisolated struct InstalledServices: UpdateServices {
    typealias Role = BundledService.Role

    @concurrent
    func preflight() async throws -> Bool {
        try BundledService.requirePreviousServicesRemoved()
        let agent = await BundledService(.userAgent).inspect()
        let helper = await BundledService(.networkHelper).inspect()
        try Self.validate(.userAgent, state: agent, job: Self.jobStatus(.userAgent))
        try Self.validate(.networkHelper, state: helper, job: Self.jobStatus(.networkHelper))
        try Self.checkRecovery()
        return helper == .enabled
    }

    @concurrent
    func stop(_ role: Role) async throws {
        try Task.checkCancellation()
        try await BundledService(role).unregister()
        try await Self.waitForJob(role, present: false)
        try Self.checkRecovery()
    }

    @concurrent
    func restore(_ role: Role) async throws {
        switch await BundledService(role).check(retry: true) {
        case .enabled: try await Self.waitForJob(role, present: true)
        case .requiresApproval: throw Failure.approval
        case .failed: throw Failure.registration
        }
    }

    func verifyRestored(helper: Bool) async throws {
        guard
            case .managed(let path) = try DaemonEndpoint(
                environment: ProcessInfo.processInfo.environment)
        else {
            throw Failure.registration
        }
        let client = DaemonClient(path: path, clientVersion: AppUpdates.version)
        let deadline = ContinuousClock.now + .seconds(10)
        // A registered KeepAlive job may still be failing to spawn. Diagnostics sends
        // only Status to the helper, and only if it was previously registered.
        while true {
            do {
                _ = try await client.updateStatus(daemon: Self.daemon, requireHelper: helper)
                return
            } catch {
                guard ContinuousClock.now < deadline else { throw Failure.registration }
                try await Task.sleep(for: .milliseconds(250))
            }
        }
    }

    static let daemon = Bundle.main.bundleURL.appending(path: "Contents/Resources/tp-daemon")

    static func validate(_ role: Role, state: AgentState?, job: Int32) throws {
        switch (state, job) {
        case (.enabled, 0): return
        case (nil, 113) where role == .networkHelper: return
        case (.requiresApproval, _): throw Failure.approval
        default: throw Failure.registration
        }
    }

    private static func jobStatus(_ role: Role) throws -> Int32 {
        let job =
            switch role {
            case .userAgent: "gui/\(getuid())/dev.bespoke.teleport.menubar.agent"
            case .networkHelper: "system/dev.bespoke.teleport.menubar.helper"
            }
        return try BundledService.jobStatus(job)
    }

    private static func waitForJob(_ role: Role, present: Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(5)
        while true {
            let status = try jobStatus(role)
            if status == (present ? 0 : 113) { return }
            guard status == 0 || status == 113, ContinuousClock.now < deadline else {
                throw Failure.registration
            }
            try await Task.sleep(for: .milliseconds(150))
        }
    }

    private static func checkRecovery() throws {
        // The LaunchAgent inherits launchd's environment, not necessarily the menu's.
        let output = Pipe()
        guard try BundledService.launchctl(["getenv", "XDG_DATA_HOME"], output: output) == 0 else {
            throw Failure.recovery
        }
        let data = try output.fileHandleForReading.readToEnd() ?? Data()
        guard var dataHome = String(data: data, encoding: .utf8) else { throw Failure.recovery }
        if dataHome.last == "\n" { dataHome.removeLast() }
        try requireNoRecovery(
            dataHome: dataHome, home: NSHomeDirectory(),
            helperRecord: "/Library/Application Support/Teleport/helper-session.json",
            filterRecord: "/var/run/teleport-kill-switch")
    }

    static func requireNoRecovery(
        dataHome: String, home: String, helperRecord: String, filterRecord: String
    ) throws {
        let root = dataHome.isEmpty ? "\(home)/.local/share" : dataHome
        guard root.hasPrefix("/"), !root.contains(where: \.isNewline), !root.contains("\0") else {
            throw Failure.recovery
        }
        for path in [
            "\(root)/teleport/tun-session.json", "\(root)/teleport/kill-switch.json",
            helperRecord, filterRecord,
        ] {
            // fileExists can hide a permission error or a dangling recovery symlink.
            var info = stat()
            guard lstat(path, &info) == -1, errno == ENOENT else { throw Failure.recovery }
        }
    }

    enum Failure: LocalizedError {
        case approval, registration, recovery

        var errorDescription: String? {
            switch self {
            case .approval:
                "Allow Teleport in System Settings → General → Login Items & Extensions."
            case .registration:
                "Could not verify Teleport’s background services. Reopen Teleport and try again."
            case .recovery:
                "Could not confirm tunnel cleanup. Disconnect Teleport and resolve any pending recovery before updating."
            }
        }
    }
}
