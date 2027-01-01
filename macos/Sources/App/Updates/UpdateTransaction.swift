import DaemonClient
import Foundation

protocol UpdateServices {
    func preflight() async throws -> (helper: Bool, status: ConnectionSnapshot)
    func stop(_ role: BundledService.Role) async throws
    func restore(_ role: BundledService.Role) async throws
    func requiresApproval(helper: Bool) async -> Bool
    func registrationMissing(_ role: BundledService.Role) async throws -> Bool
    func failedToLaunch(_ role: BundledService.Role) async throws -> Bool
    func verifyRestored(helper: Bool) async throws
    func verifyReinstallState(helper: Bool) async throws
}

nonisolated enum UpdateError: LocalizedError {
    case busy, disconnect, unavailable, unsupported, notWritable, approval
    case installerActive, damaged, recordAccess, recovery, incomplete

    var errorDescription: String? {
        switch self {
        case .installerActive:
            "An update may still be installing. Wait for Teleport to reopen. If the update failed, restart your Mac and open Teleport again."
        case .damaged:
            "Teleport couldn’t read the update record. Continue to start the agent without changing the network helper, or quit to keep the record."
        case .recordAccess:
            "Check permissions for ~/Library/Application Support/dev.bespoke.teleport.update.json and its folder, then reopen Teleport."
        case .busy: "Wait for Teleport to finish its current operation and check for updates again."
        case .disconnect:
            "Disconnect Teleport and finish any pending network recovery before updating."
        case .approval: "Allow Teleport in System Settings → General → Login Items & Extensions."
        case .unavailable:
            "Couldn’t verify that this copy’s background services are idle. Restart Teleport and try again."
        case .recovery:
            "Open Teleport again to restore its background services. Check Login Items & Extensions if macOS asks for approval."
        case .incomplete:
            "Some background services aren’t responding. Check Login Items & Extensions, then reopen Teleport to retry."
        case .notWritable:
            "Teleport needs write access to the app and its folder. Ask the owner of this copy to update it."
        case .unsupported:
            "This update isn’t a full Teleport disk image. Check for updates again later."
        }
    }
}

/// The exclusive lock pairs with the daemon and helper's shared session locks. A status
/// check alone would leave time for `tp connect` between the check and unregistering.
final class UpdateTransaction {
    private let marker = "dev.bespoke.teleport.updating"
    private let services: any UpdateServices
    private let bundle: URL
    private let receipt: URL
    private var pending: (lock: FileHandle, helper: Bool)?
    var prepared: Bool { pending != nil }

    init(
        services: any UpdateServices = InstalledServices(), bundle: URL = Bundle.main.bundleURL,
        receipt: URL = URL.applicationSupportDirectory.appending(
            path: "dev.bespoke.teleport.update.json")
    ) {
        self.services = services
        self.bundle = bundle
        self.receipt = receipt
    }

    // A CLI connection must not start while macOS asks permission to remove the old helper.
    func lockForMigration() throws -> FileHandle { try acquire(LOCK_EX) }

    private func acquire(_ mode: Int32) throws -> FileHandle {
        let fd = open(bundle.path, O_RDONLY | O_CLOEXEC | O_DIRECTORY | O_NOFOLLOW)
        guard fd >= 0 else { throw UpdateError.unavailable }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        guard flock(fd, mode | LOCK_NB) == 0 else { throw UpdateError.busy }
        return handle
    }

    // Sparkle watches the old process, not a second launch of the same bundle. Only a
    // different boot proves the external installer can no longer replace that bundle.
    private func bootSession() throws -> String {
        var bytes = [UInt8](repeating: 0, count: 37)
        var size = bytes.count
        guard sysctlbyname("kern.bootsessionuuid", &bytes, &size, nil, 0) == 0,
            size == bytes.count,
            let id = UUID(uuidString: String(decoding: bytes.dropLast(), as: UTF8.self))
        else { throw UpdateError.unavailable }
        return id.uuidString
    }

    func prepare() async throws {
        let lock = try acquire(LOCK_EX)
        let (helper, snapshot) = try await services.preflight()
        guard snapshot.stage == .disconnected,
            snapshot.killSwitch == nil || snapshot.killSwitch == .enabled
        else { throw UpdateError.disconnect }
        var info = stat()
        guard lstat(receipt.path, &info) == -1, errno == ENOENT else {
            throw UpdateError.recovery
        }
        let boot = try bootSession()
        try JSONEncoder().encode(helper).write(to: receipt, options: .atomic)
        guard fsetxattr(lock.fileDescriptor, marker, boot, boot.utf8.count, 0, XATTR_CREATE) == 0
        else {
            try clearReceipt()
            throw UpdateError.notWritable
        }
        pending = (lock, helper)
        do {
            try await services.stop(.userAgent)
            if helper { try await services.stop(.networkHelper) }
        } catch {
            try await cancel()
            throw error
        }
    }

    func cancel() async throws {
        guard let pending else { return }
        self.pending = nil
        defer { try? pending.lock.close() }
        // Let services take shared locks without letting a concurrent reinstall swap the app.
        guard flock(pending.lock.fileDescriptor, LOCK_SH | LOCK_NB) == 0 else {
            throw UpdateError.recovery
        }
        try unmark(pending.lock)
        try await restore(helper: pending.helper, under: pending.lock)
        try clearReceipt()
    }

    enum Launch: Equatable {
        case normal, maintenance
        case reinstall(helper: Bool)
    }

    func recover(_ launch: Launch = .normal) async throws -> Bool {
        // The marker is shared across logins; the receipt belongs to just one user.
        // Check the installed directory even when this user has no receipt.
        let lock = try acquire(LOCK_SH)
        defer { try? lock.close() }
        var bytes = [UInt8](repeating: 0, count: 36)
        let count = fgetxattr(lock.fileDescriptor, marker, &bytes, bytes.count, 0, 0)
        if count >= 0 {
            guard launch == .normal else { throw UpdateError.recovery }
            let saved = String(decoding: bytes, as: UTF8.self)
            guard count == bytes.count, let id = UUID(uuidString: saved),
                try id.uuidString != bootSession()
            else { throw UpdateError.installerActive }
            try unmark(lock)
        } else if errno != ENOATTR {
            throw UpdateError.recovery
        }
        var info = stat()
        guard lstat(receipt.path, &info) == 0 else {
            guard errno == ENOENT else { throw UpdateError.recordAccess }
            // Manual replacement has no Sparkle receipt. Use its pre-swap helper snapshot
            // only after ruling out a pending update under the same bundle lock.
            if case .reinstall(let helper) = launch {
                try await restore(helper: helper, under: lock)
                try await services.verifyReinstallState(helper: helper)
                return true
            }
            return count >= 0
        }
        guard launch == .normal else { throw UpdateError.recovery }
        guard info.st_mode & S_IFMT == S_IFREG else { throw UpdateError.recordAccess }
        guard let data = try? Data(contentsOf: receipt),
            let helper = try? JSONDecoder().decode(Bool.self, from: data)
        else { throw UpdateError.damaged }
        try await restore(helper: helper, under: lock)
        try clearReceipt()
        return true
    }

    // A stale job can disappear while macOS rejects registration in this process.
    // Never retry on denial, a timeout alone or an ambiguous service state.
    func canRetryReinstall(after error: Error, helper: Bool) async -> Bool {
        guard error as? UpdateError == .incomplete else { return false }
        let roles: [BundledService.Role] = helper ? [.networkHelper, .userAgent] : [.userAgent]
        for role in roles {
            if (try? await services.registrationMissing(role)) == true { return true }
        }
        return false
    }

    private func unmark(_ lock: FileHandle) throws {
        guard fremovexattr(lock.fileDescriptor, marker, 0) == 0 else { throw UpdateError.recovery }
    }

    private func restore(helper: Bool, under lock: FileHandle) async throws {
        // Still try the agent if the helper needs fresh approval.
        let helperReady = helper ? (try? await services.restore(.networkHelper)) != nil : true
        do {
            try await services.restore(.userAgent)
            let verifyHelper = helper && helperReady
            do {
                try await services.verifyRestored(helper: verifyHelper)
            } catch UpdateError.incomplete {
                try await repairStaleJobs(helper: verifyHelper, under: lock)
                try await services.verifyRestored(helper: verifyHelper)
            }
            guard helperReady else { throw UpdateError.incomplete }
        } catch {
            // macOS may revoke approval after registration, on the first failed spawn.
            if await services.requiresApproval(helper: helper) { throw UpdateError.approval }
            throw UpdateError.incomplete
        }
    }

    // macOS may reuse the previous ad-hoc signature even after unregistering.
    // Never reset a job merely because the handshake timed out.
    private func repairStaleJobs(helper: Bool, under lock: FileHandle) async throws {
        let fd = lock.fileDescriptor
        var original = stat()
        var current = stat()
        guard flock(fd, LOCK_EX | LOCK_NB) == 0,
            fstat(fd, &original) == 0, lstat(bundle.path, &current) == 0,
            original.st_dev == current.st_dev, original.st_ino == current.st_ino
        else { throw UpdateError.incomplete }
        let roles: [BundledService.Role] = helper ? [.networkHelper, .userAgent] : [.userAgent]
        var failed: [BundledService.Role] = []
        for role in roles {
            if (try? await services.failedToLaunch(role)) == true { failed.append(role) }
        }
        guard !failed.isEmpty else { throw UpdateError.incomplete }
        // Never let a helper failure strand an agent that we stopped.
        var complete = true
        for role in failed {
            do { try await services.stop(role) } catch { complete = false }
        }
        guard flock(fd, LOCK_SH | LOCK_NB) == 0 else { throw UpdateError.incomplete }
        var retryHelper = false
        for role in failed {
            do { try await services.restore(role) } catch {
                if role == .networkHelper { retryHelper = true } else { complete = false }
            }
        }
        // After approval macOS 27 can reject the first helper registration against the
        // previous signature. Retry once only if neither SMAppService nor launchd has it.
        if retryHelper, try await services.registrationMissing(.networkHelper) {
            try await services.restore(.networkHelper)
        }
        guard complete else { throw UpdateError.incomplete }
    }

    func clearReceipt() throws {
        // A concurrent recovery may have already cleared it while the alert was open.
        guard unlink(receipt.path) == 0 || errno == ENOENT else { throw UpdateError.recordAccess }
    }
}
