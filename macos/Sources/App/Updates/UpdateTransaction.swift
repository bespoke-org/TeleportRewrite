import DaemonClient
import Foundation

protocol UpdateServices {
    func preflight() async throws -> (helper: Bool, status: ConnectionSnapshot)
    func stop(_ role: BundledService.Role) async throws
    func restore(_ role: BundledService.Role) async throws
    func verifyRestored(helper: Bool) async throws
}

nonisolated enum UpdateError: LocalizedError {
    case busy, disconnect, unavailable, recovery, incomplete, unsupported, notWritable, approval

    var errorDescription: String? {
        switch self {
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
            "Teleport can’t mark this installation for replacement. Ask the owner of the app to update it."
        case .unsupported:
            "This update isn’t a full Teleport disk image. Check for updates again later."
        }
    }
}

/// The exclusive lock pairs with the daemon and helper's shared session locks. A status
/// check alone would leave time for `tp connect` between the check and unregistering.
final class UpdateTransaction {
    private struct Receipt: Codable {
        let build: String
        let helper: Bool
    }

    private let marker = "dev.bespoke.teleport.updating"
    private let services: any UpdateServices
    private let bundle: URL
    private let receipt: URL
    private var lock: FileHandle?
    private var pending: Receipt?
    var prepared: Bool { pending != nil && lock != nil }

    init(services: any UpdateServices, bundle: URL, receipt: URL) {
        self.services = services
        self.bundle = bundle
        self.receipt = receipt
    }

    private func acquire(_ mode: Int32) throws -> Int32 {
        let fd = open(bundle.path, O_RDONLY | O_CLOEXEC | O_DIRECTORY | O_NOFOLLOW)
        guard fd >= 0 else { throw UpdateError.unavailable }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        guard flock(fd, mode | LOCK_NB) == 0 else { throw UpdateError.busy }
        lock = handle
        return fd
    }

    func prepare(build: String) async throws {
        guard lock == nil, pending == nil else { throw UpdateError.busy }
        let fd = try acquire(LOCK_EX)
        do {
            let (helper, snapshot) = try await services.preflight()
            guard snapshot.stage == .disconnected,
                snapshot.killSwitch == nil || snapshot.killSwitch == .enabled
            else { throw UpdateError.disconnect }
            let record = Receipt(build: build, helper: helper)
            // Write before the first unregister. Even force-quit during download must be recoverable.
            let data = try JSONEncoder().encode(record)
            guard !FileManager.default.fileExists(atPath: receipt.path) else {
                throw UpdateError.recovery
            }
            try data.write(to: receipt, options: .atomic)
            // The menu's flock disappears on exit, before Sparkle replaces this directory.
            // Mark only the old inode. A non-writable installation must be updated manually.
            guard fsetxattr(fd, marker, nil, 0, 0, XATTR_CREATE) == 0 else {
                try clearReceipt()
                throw UpdateError.notWritable
            }
            pending = record
            try await services.stop(.userAgent)
            if helper { try await services.stop(.networkHelper) }
        } catch {
            try await cancel()
            throw error
        }
    }

    func cancel() async throws {
        guard let pending else {
            lock = nil
            return
        }
        try await restore(pending)
    }

    func recover(build: String, maintenance: Bool = false, confirmInterrupted: () -> Bool)
        async throws -> Bool
    {
        let data: Data
        do { data = try Data(contentsOf: receipt) } catch CocoaError.fileReadNoSuchFile {
            return false
        }
        guard !maintenance else { throw UpdateError.recovery }
        let saved = try JSONDecoder().decode(Receipt.self, from: data)
        // Exclude a live installer, not an already restored daemon serving a session.
        // Retry registration never restarts an enabled service.
        let fd = try acquire(LOCK_SH)
        defer { lock = nil }
        if saved.build == build, fgetxattr(fd, marker, nil, 0, 0, 0) >= 0, !confirmInterrupted() {
            throw CancellationError()
        }
        try await restore(saved)
        return true
    }

    private func restore(_ saved: Receipt) async throws {
        // Restored processes need the shared lock for startup recovery. After a successful
        // replacement the new bundle has never been marked.
        guard let fd = lock?.fileDescriptor else { throw UpdateError.recovery }
        if fgetxattr(fd, marker, nil, 0, 0, 0) >= 0 {
            guard fremovexattr(fd, marker, 0) == 0 else {
                lock = nil
                throw UpdateError.recovery
            }
        } else if errno != ENOATTR {
            lock = nil
            throw UpdateError.recovery
        }
        lock = nil
        // Still try the agent if the helper needs fresh approval.
        var failed = false
        if saved.helper {
            do { try await services.restore(.networkHelper) } catch { failed = true }
        }
        do { try await services.restore(.userAgent) } catch { failed = true }
        guard !failed else { throw UpdateError.incomplete }
        do { try await services.verifyRestored(helper: saved.helper) } catch {
            throw UpdateError.incomplete
        }
        try clearReceipt()
        pending = nil
    }

    func clearReceipt() throws {
        try FileManager.default.removeItem(at: receipt)
    }
}
