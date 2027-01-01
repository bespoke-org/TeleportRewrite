import AppKit
import DaemonClient
import Darwin
import Foundation

nonisolated struct InstalledServices: UpdateServices {
    typealias Role = BundledService.Role

    // A denied registration may be reported only by the instance that attempted it.
    private let agent = BundledService(.userAgent, forUpdate: true)
    private let networkHelper = BundledService(.networkHelper, forUpdate: true)

    private func service(_ role: Role) -> BundledService {
        role == .userAgent ? agent : networkHelper
    }

    @concurrent
    func preflight() async throws -> (helper: Bool, status: ConnectionSnapshot) {
        guard let id = Bundle.main.bundleIdentifier else { throw UpdateError.unavailable }
        let copies = NSRunningApplication.runningApplications(withBundleIdentifier: id)
        guard copies.allSatisfy({ $0 == .current }) else { throw UpdateError.busy }
        try Self.requireWritableInstallation(Bundle.main.bundleURL)
        try BundledService.requirePreviousServicesRemoved()
        let agent = await self.agent.inspect()
        let helper = await networkHelper.inspect()
        try Self.validate(.userAgent, state: agent, job: Self.jobStatus(.userAgent))
        try Self.validate(.networkHelper, state: helper, job: Self.jobStatus(.networkHelper))
        try Self.checkRecovery()
        let enabled = helper == .enabled
        return (enabled, try await status(helper: enabled))
    }

    @concurrent
    func stop(_ role: Role) async throws {
        try Task.checkCancellation()
        try await service(role).unregister()
        let deadline = ContinuousClock.now + .seconds(5)
        while try Self.hasJob(role) {
            guard ContinuousClock.now < deadline else { throw UpdateError.unavailable }
            try await Task.sleep(for: .milliseconds(150))
        }
        try Self.checkRecovery()
    }

    func restore(_ role: Role) async throws {
        guard await service(role).check(retry: true) == .enabled else {
            throw UpdateError.unavailable
        }
    }

    func requiresApproval(helper: Bool) async -> Bool {
        if await self.agent.inspect() == .requiresApproval { return true }
        guard helper else { return false }
        return await networkHelper.inspect() == .requiresApproval
    }

    @concurrent
    func registrationMissing(_ role: Role) async throws -> Bool {
        // Give macOS time to apply the new approval before checking for a missing job.
        try await Task.sleep(for: .seconds(1))
        let job = service(role)
        if await job.inspect() == .enabled { return false }
        guard await job.canRetryMissingRegistration, try !Self.hasJob(role)
        else { throw UpdateError.incomplete }
        try Self.checkRecovery()
        return true
    }

    // SMAppService reports .enabled even when launchd rejected the new executable.
    // As in install.sh, an unknown launchctl format must not trigger a restart.
    @concurrent
    func failedToLaunch(_ role: Role) async throws -> Bool {
        let output = Pipe()
        // Drain while launchctl runs: a large inherited environment can fill the pipe.
        async let snapshotData = output.fileHandleForReading.readToEnd()
        defer { try? output.fileHandleForWriting.close() }
        guard try BundledService.launchctl(["print", Self.job(role)], output: output) == 0,
            let data = try await snapshotData,
            let snapshot = String(data: data, encoding: .utf8), Self.failedToLaunch(snapshot),
            await service(role).inspect() == .enabled
        else { return false }
        try Self.checkRecovery()
        return true
    }

    static func failedToLaunch(_ snapshot: String) -> Bool {
        let lines = snapshot.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }
        return lines.contains("parent bundle identifier = dev.bespoke.teleport.menubar")
            && lines.contains("job state = spawn failed")
            && lines.contains(where: { $0.hasPrefix("last exit code = 78:") })
            && !lines.contains("state = running")
            && !lines.contains(where: { $0.hasPrefix("pid = ") })
    }

    @concurrent
    func verifyRestored(helper: Bool) async throws {
        try Self.requireXray(in: Bundle.main.bundleURL)
        // launchd retries a stale ad-hoc registration after ten seconds on macOS 27.
        let deadline = ContinuousClock.now + .seconds(12)
        // A registered KeepAlive job may still be failing to spawn. Both jobs and the
        // live handshake must be ready within the same retry window.
        repeat {
            if try Self.hasJob(.userAgent), try !helper || Self.hasJob(.networkHelper),
                (try? await status(helper: helper)) != nil
            {
                return
            }
            try await Task.sleep(for: .milliseconds(250))
        } while ContinuousClock.now < deadline
        throw UpdateError.incomplete
    }

    @concurrent
    func verifyReinstallState(helper: Bool) async throws {
        // A missing launchd job alone doesn't prove the helper was never enabled.
        let state = await networkHelper.inspect()
        try Self.validate(.networkHelper, state: state, job: Self.jobStatus(.networkHelper))
        guard (state == .enabled) == helper else { throw UpdateError.unavailable }
        try Self.checkRecovery()
    }

    // Sparkle cannot elevate. Reject before pausing services, not after download.
    static func requireWritableInstallation(_ bundle: URL) throws {
        var info = stat()
        guard geteuid() != 0, lstat(bundle.path, &info) == 0, info.st_uid == geteuid(),
            info.st_mode & S_IFMT == S_IFDIR, access(bundle.path, W_OK | X_OK) == 0,
            access(bundle.deletingLastPathComponent().path, W_OK | X_OK) == 0
        else { throw UpdateError.notWritable }
    }

    static func requireXray(in bundle: URL) throws {
        let xray = bundle.appending(path: "Contents/MacOS/xray")
        guard FileManager.default.isExecutableFile(atPath: xray.path),
            try xray.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile == true
        else { throw UpdateError.unavailable }
    }

    private func status(helper: Bool) async throws -> ConnectionSnapshot {
        guard
            case .managed(let path) = try DaemonEndpoint(
                environment: ProcessInfo.processInfo.environment)
        else {
            throw UpdateError.unavailable
        }
        let client = DaemonClient(path: path, clientVersion: AppUpdates.version)
        return try await client.updateStatus(
            daemon: Bundle.main.bundleURL.appending(path: "Contents/Resources/tp-daemon"),
            requireHelper: helper)
    }

    static func validate(_ role: Role, state: AgentState?, job: Int32) throws {
        switch (state, job) {
        case (.enabled, 0): return
        case (nil, 113) where role == .networkHelper: return
        case (.requiresApproval, _): throw UpdateError.approval
        default: throw UpdateError.unavailable
        }
    }

    private static func job(_ role: Role) -> String {
        switch role {
        case .userAgent: "gui/\(getuid())/dev.bespoke.teleport.menubar.agent"
        case .networkHelper: "system/dev.bespoke.teleport.menubar.helper"
        }
    }

    private static func jobStatus(_ role: Role) throws -> Int32 {
        try BundledService.jobStatus(job(role))
    }

    private static func hasJob(_ role: Role) throws -> Bool {
        switch try jobStatus(role) {
        case 0: true
        case 113: false
        default: throw UpdateError.unavailable
        }
    }

    @concurrent
    static func hasNoState() async -> Bool {
        guard let directory = try? checkRecovery() else { return false }
        var info = stat()
        return lstat(directory, &info) == -1 && errno == ENOENT
    }

    // Return the checked state directory so first launch can also exclude existing CLI users.
    @discardableResult
    static func checkRecovery() throws -> String {
        // The LaunchAgent inherits launchd's environment, not necessarily the menu's.
        let output = Pipe()
        guard try BundledService.launchctl(["getenv", "XDG_DATA_HOME"], output: output) == 0 else {
            throw UpdateError.disconnect
        }
        let data = try output.fileHandleForReading.readToEnd() ?? Data()
        guard var dataHome = String(data: data, encoding: .utf8) else {
            throw UpdateError.disconnect
        }
        if dataHome.last == "\n" { dataHome.removeLast() }
        return try requireNoRecovery(
            dataHome: dataHome, home: NSHomeDirectory(),
            helperRecord: "/Library/Application Support/Teleport/helper-session.json",
            filterRecord: "/var/run/teleport-kill-switch")
    }

    @discardableResult
    static func requireNoRecovery(
        dataHome: String, home: String, helperRecord: String, filterRecord: String
    ) throws -> String {
        let root = dataHome.isEmpty ? "\(home)/.local/share" : dataHome
        guard root.hasPrefix("/"), !root.contains(where: \.isNewline), !root.contains("\0") else {
            throw UpdateError.disconnect
        }
        for path in [
            "\(root)/teleport/tun-session.json", "\(root)/teleport/kill-switch.json",
            helperRecord, filterRecord,
        ] {
            // fileExists can hide a permission error or a dangling recovery symlink.
            var info = stat()
            guard lstat(path, &info) == -1, errno == ENOENT else { throw UpdateError.disconnect }
        }
        return "\(root)/teleport"
    }
}
