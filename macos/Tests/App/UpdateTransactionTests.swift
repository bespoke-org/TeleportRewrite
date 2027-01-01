import DaemonClient
import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
final class UpdateTransactionTests {
    private final class Jobs: UpdateServices {
        var helper = true
        var fail: String?
        var checkLock: () throws -> Void = {}
        var log: [String] = []
        func verifyRestored(helper: Bool) throws {
            try checkLock()
            try record("verify helper=\(helper)")
            if staleAgent || staleHelper || neverReady { throw UpdateError.incomplete }
        }

        func verifyReinstallState(helper: Bool) throws {
            try record("confirm helper=\(helper)")
        }

        var approvalRequired = false
        func requiresApproval(helper: Bool) -> Bool { approvalRequired }

        var missingHelper = false
        var transientFailure = false
        func registrationMissing(_ role: BundledService.Role) throws -> Bool {
            guard role == .networkHelper else { return false }
            if approvalRequired || (!missingHelper && fail != nil) { throw UpdateError.incomplete }
            return missingHelper
        }

        var neverReady = false
        var staleAgent = false
        var staleHelper = false
        var failNewHelper = false
        func failedToLaunch(_ role: BundledService.Role) -> Bool {
            !approvalRequired && (role == .userAgent ? staleAgent : staleHelper)
        }

        var fields = #""stage":"disconnected""#
        func preflight() throws -> (helper: Bool, status: ConnectionSnapshot) {
            (
                helper,
                try JSONDecoder().decode(ConnectionSnapshot.self, from: Data("{\(fields)}".utf8))
            )
        }
        func stop(_ role: BundledService.Role) throws {
            try record("stop \(role)")
            if role == .userAgent {
                staleAgent = false
            } else {
                staleHelper = false
                if failNewHelper { fail = "restore networkHelper" }
            }
        }
        func restore(_ role: BundledService.Role) throws {
            try checkLock()
            defer { if transientFailure && role == .networkHelper { fail = nil } }
            try record("restore \(role)")
        }
        private func record(_ event: String) throws {
            log.append(event)
            if event == fail { throw UpdateError.unavailable }
        }
    }

    private let jobs = Jobs()
    private let root = URL.temporaryDirectory.appending(path: UUID().uuidString)
    private var bundle: URL { root.appending(path: "Teleport.app") }
    private var receipt: URL { root.appending(path: "receipt") }
    private var transaction: UpdateTransaction {
        UpdateTransaction(services: jobs, bundle: bundle, receipt: receipt)
    }

    init() throws {
        try FileManager.default.createDirectory(at: bundle, withIntermediateDirectories: true)
        jobs.checkLock = { [bundle] in
            // Services can start, but another login must not replace the app mid-recovery.
            let fd = open(bundle.path, O_RDONLY | O_CLOEXEC | O_DIRECTORY)
            try #require(fd >= 0)
            defer {
                _ = flock(fd, LOCK_UN)
                close(fd)
            }
            #expect(flock(fd, LOCK_EX | LOCK_NB) == -1)
            #expect(flock(fd, LOCK_SH | LOCK_NB) == 0)
        }
    }

    deinit { try? FileManager.default.removeItem(at: root) }

    @Test(arguments: [
        #""stage":"connected","mode":"proxy""#, #""stage":"connecting""#,
        #""stage":"waiting_for_network""#, #""stage":"disconnecting""#,
        #""stage":"disconnected","kill_switch":"armed""#,
        #""stage":"disconnected","kill_switch":"unknown""#,
    ])
    func rejectsNonIdleStatus(_ fields: String) async throws {
        let update = transaction
        jobs.fields = fields
        await #expect(throws: UpdateError.disconnect) { try await update.prepare() }
        #expect(!update.prepared)
        #expect(jobs.log.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    private func acquireSessionLock() async throws -> FileHandle {
        let fd = open(bundle.path, O_RDONLY | O_CLOEXEC | O_DIRECTORY)
        try #require(fd >= 0)
        let session = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        try await waitUntil { flock(fd, LOCK_SH | LOCK_NB) == 0 }
        return session
    }

    @Test func sessionLockExcludesUpdatesInBothDirections() async throws {
        let session = try await acquireSessionLock()
        defer { try? session.close() }
        let update = transaction
        await #expect(throws: UpdateError.busy) { try await update.prepare() }
        #expect(jobs.log.isEmpty)
        try #require(flock(session.fileDescriptor, LOCK_UN) == 0)
        try await update.prepare()
        #expect(flock(session.fileDescriptor, LOCK_SH | LOCK_NB) == -1)
        await #expect(throws: UpdateError.busy) { _ = try await transaction.recover() }
        #expect(jobs.log == ["stop userAgent", "stop networkHelper"])
        try await update.cancel()
        try await acquireSessionLock().close()
        #expect(jobs.log == restored)
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func earlierRecoveryIntentCannotBeReplaced() async throws {
        let earlier = Data("incomplete".utf8)
        try earlier.write(to: receipt)
        await #expect(throws: UpdateError.recovery) { try await transaction.prepare() }
        await #expect(throws: UpdateError.damaged) { _ = try await transaction.recover() }
        #expect(try Data(contentsOf: receipt) == earlier)
        try transaction.clearReceipt()
        #expect(try await !transaction.recover())
        #expect(jobs.log.isEmpty)
    }

    @Test func unreadableRecordRequiresExplicitRecoveryAndNeverGuessesHelperState() async throws {
        try Data("true".utf8).write(to: receipt)
        try #require(chmod(receipt.path, 0) == 0)
        await #expect(throws: UpdateError.recovery) {
            _ = try await transaction.recover(.maintenance)
        }
        await #expect(throws: UpdateError.damaged) { _ = try await transaction.recover() }
        #expect(jobs.log.isEmpty)
        #expect(FileManager.default.fileExists(atPath: receipt.path))
        try transaction.clearReceipt()
        #expect(try await !transaction.recover())
    }

    @Test func discardingAnAlreadyClearedReceiptSucceeds() throws {
        try transaction.clearReceipt()
        #expect(jobs.log.isEmpty)
    }

    @Test func aDirectoryIsNeverTreatedAsADiscardableRecord() async throws {
        try FileManager.default.createDirectory(at: receipt, withIntermediateDirectories: false)
        let file = receipt.appending(path: "keep")
        try Data().write(to: file)
        await #expect(throws: UpdateError.recordAccess) { _ = try await transaction.recover() }
        #expect(throws: UpdateError.recordAccess) { try transaction.clearReceipt() }
        #expect(FileManager.default.fileExists(atPath: file.path))
        #expect(jobs.log.isEmpty)
    }

    private let restored = [
        "stop userAgent", "stop networkHelper", "restore networkHelper", "restore userAgent",
        "verify helper=true",
    ]

    @Test func failedUnregisterRestoresBothJobs() async throws {
        jobs.fail = "stop networkHelper"
        await #expect(throws: UpdateError.unavailable) { try await transaction.prepare() }
        #expect(jobs.log == restored)
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func oldCopyCannotResumeUntilTheInstallerIsGone() async throws {
        jobs.helper = false
        try await transaction.prepare()
        // Simulate process exit: only the marker, not a lingering descriptor, can block startup.
        try await acquireSessionLock().close()
        await #expect(throws: UpdateError.recovery) {
            _ = try await transaction.recover(.maintenance)
        }
        await #expect(throws: UpdateError.installerActive) { _ = try await transaction.recover() }
        let otherLogin = UpdateTransaction(
            services: jobs, bundle: bundle, receipt: root.appending(path: "other"))
        await #expect(throws: UpdateError.installerActive) { _ = try await otherLogin.recover() }
        #expect(jobs.log == ["stop userAgent"])
        // Simulate an interrupted update from an earlier boot.
        let marker = "dev.bespoke.teleport.updating"
        let previous = UUID().uuidString
        try #require(
            setxattr(bundle.path, marker, previous, previous.utf8.count, 0, XATTR_REPLACE) == 0)
        #expect(try await transaction.recover())
        #expect(jobs.log == ["stop userAgent", "restore userAgent", "verify helper=false"])
        #expect(getxattr(bundle.path, marker, nil, 0, 0, 0) == -1)
    }

    @Test(arguments: [false, true])
    func reinstallVerifiesOnlyPreviouslyUsedServices(helper: Bool) async throws {
        jobs.staleAgent = !helper
        jobs.staleHelper = helper
        let role = helper ? "networkHelper" : "userAgent"
        let start = helper ? ["restore networkHelper", "restore userAgent"] : ["restore userAgent"]
        let verify = "verify helper=\(helper)"
        #expect(try await transaction.recover(.reinstall(helper: helper)))
        #expect(
            jobs.log == start + [
                verify, "stop \(role)", "restore \(role)", verify, "confirm helper=\(helper)",
            ])
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func reinstallRejectsUnconfirmedHelperStateEvenWhenAgentResponds() async {
        jobs.fail = "confirm helper=false"
        await #expect(throws: UpdateError.unavailable) {
            _ = try await transaction.recover(.reinstall(helper: false))
        }
        #expect(jobs.log == ["restore userAgent", "verify helper=false", "confirm helper=false"])
    }

    @Test func reinstallOnlyRetriesAConfirmedMissingRegistration() async {
        let update = transaction
        #expect(await !update.canRetryReinstall(after: UpdateError.incomplete, helper: true))
        jobs.missingHelper = true
        #expect(await !update.canRetryReinstall(after: UpdateError.approval, helper: true))
        #expect(await !update.canRetryReinstall(after: UpdateError.incomplete, helper: false))
        #expect(await update.canRetryReinstall(after: UpdateError.incomplete, helper: true))
    }

    @Test func reinstallNeverStopsJobsOnTimeoutOrDenial() async throws {
        jobs.neverReady = true
        for approval in [false, true] {
            jobs.approvalRequired = approval
            let expected: UpdateError = approval ? .approval : .incomplete
            await #expect(throws: expected) {
                _ = try await transaction.recover(.reinstall(helper: true))
            }
        }
        #expect(jobs.log.filter { $0 == "verify helper=true" }.count == 2)
        #expect(!jobs.log.contains { $0.hasPrefix("stop ") })
    }

    @Test func reinstallCannotConsumeAnotherUpdatesReceiptOrMarker() async throws {
        let data = Data("true".utf8)
        try data.write(to: receipt)
        await #expect(throws: UpdateError.recovery) {
            _ = try await transaction.recover(.reinstall(helper: false))
        }
        #expect(try Data(contentsOf: receipt) == data)
        try FileManager.default.removeItem(at: receipt)
        let marker = "dev.bespoke.teleport.updating"
        let previous = UUID().uuidString
        try #require(setxattr(bundle.path, marker, previous, previous.utf8.count, 0, 0) == 0)
        await #expect(throws: UpdateError.recovery) {
            _ = try await transaction.recover(.reinstall(helper: true))
        }
        #expect(getxattr(bundle.path, marker, nil, 0, 0, 0) == previous.utf8.count)
        #expect(jobs.log.isEmpty)
    }

    @Test func staleAgentRepairRequiresExclusiveAccessAndVerifiesAgain() async throws {
        try Data("true".utf8).write(to: receipt)
        jobs.staleAgent = true
        let session = try await acquireSessionLock()
        await #expect(throws: UpdateError.incomplete) { _ = try await transaction.recover() }
        #expect(!jobs.log.contains("stop userAgent"))
        try #require(flock(session.fileDescriptor, LOCK_UN) == 0)
        try session.close()
        jobs.log.removeAll()
        #expect(try await transaction.recover())
        #expect(
            jobs.log == [
                "restore networkHelper", "restore userAgent", "verify helper=true",
                "stop userAgent", "restore userAgent", "verify helper=true",
            ])
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func approvalRevokedAfterLaunchKeepsReceiptUntilRetrySucceeds() async throws {
        try Data("true".utf8).write(to: receipt)
        let update = transaction
        jobs.staleAgent = true
        jobs.staleHelper = true
        jobs.approvalRequired = true
        await #expect(throws: UpdateError.approval) { _ = try await update.recover() }
        #expect(jobs.log == ["restore networkHelper", "restore userAgent", "verify helper=true"])
        #expect(try Data(contentsOf: receipt) == Data("true".utf8))

        jobs.approvalRequired = false
        jobs.log.removeAll()
        #expect(try await update.recover())
        #expect(
            jobs.log == [
                "restore networkHelper", "restore userAgent", "verify helper=true",
                "stop networkHelper", "stop userAgent", "restore networkHelper",
                "restore userAgent", "verify helper=true",
            ])
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test(arguments: [false, true])
    func retriesOnlyAMissingHelperAfterStaleSpawn(transient: Bool) async throws {
        try Data("true".utf8).write(to: receipt)
        jobs.staleHelper = true
        jobs.failNewHelper = true
        jobs.missingHelper = true
        jobs.transientFailure = transient
        if transient {
            #expect(try await transaction.recover())
            #expect(jobs.log.last == "verify helper=true")
            #expect(!FileManager.default.fileExists(atPath: receipt.path))
        } else {
            await #expect(throws: UpdateError.incomplete) { _ = try await transaction.recover() }
            #expect(try Data(contentsOf: receipt) == Data("true".utf8))
        }
        #expect(jobs.log.filter { $0 == "restore networkHelper" }.count == 3)
    }

    @Test(arguments: [false, true])
    func immediateApprovalRetainsTheRecord(helper: Bool) async throws {
        let data = Data(String(helper).utf8)
        try data.write(to: receipt)
        jobs.approvalRequired = true
        jobs.fail = helper ? "restore networkHelper" : "restore userAgent"
        await #expect(throws: UpdateError.approval) { _ = try await transaction.recover() }
        #expect(try Data(contentsOf: receipt) == data)
        #expect(jobs.log.contains("restore userAgent"))
        #expect(!jobs.log.contains("stop userAgent"))
    }

    @Test func lateHelperRegistrationStillNeedsAHandshake() async throws {
        try Data("true".utf8).write(to: receipt)
        jobs.staleHelper = true
        jobs.failNewHelper = true
        jobs.transientFailure = true
        #expect(try await transaction.recover())
        #expect(jobs.log.filter { $0 == "restore networkHelper" }.count == 2)
        #expect(jobs.log.last == "verify helper=true")
    }

    @Test func failedSecondHandshakeRetainsReceiptWithoutLooping() async throws {
        try Data("false".utf8).write(to: receipt)
        jobs.staleAgent = true
        jobs.neverReady = true
        await #expect(throws: UpdateError.incomplete) { _ = try await transaction.recover() }
        #expect(jobs.log.filter { $0 == "verify helper=false" }.count == 2)
        #expect(jobs.log.filter { $0 == "stop userAgent" }.count == 1)
        #expect(FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test(arguments: [true, false])
    func agentRecoversEvenWhenHelperNeedsApproval(bothStale: Bool) async throws {
        try Data("true".utf8).write(to: receipt)
        jobs.staleAgent = true
        jobs.staleHelper = bothStale
        jobs.failNewHelper = bothStale
        if !bothStale { jobs.fail = "restore networkHelper" }
        await #expect(throws: UpdateError.incomplete) { _ = try await transaction.recover() }
        #expect(jobs.log.contains("stop networkHelper") == bothStale)
        #expect(jobs.log.contains("stop userAgent"))
        #expect(jobs.log.filter { $0 == "restore userAgent" }.count == 2)
        #expect(FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func relaunchRetriesAfterFailedHelperRestoration() async throws {
        try await transaction.prepare()
        try FileManager.default.moveItem(at: bundle, to: root.appending(path: "Old.app"))
        try FileManager.default.createDirectory(at: bundle, withIntermediateDirectories: false)
        for failure in ["restore networkHelper", "verify helper=true"] {
            jobs.log.removeAll()
            jobs.fail = failure
            await #expect(throws: UpdateError.incomplete) { _ = try await transaction.recover() }
            #expect(jobs.log.prefix(2) == ["restore networkHelper", "restore userAgent"])
            #expect(FileManager.default.fileExists(atPath: receipt.path))
        }
        jobs.fail = nil
        // The agent may already be carrying a session by the time the menu reopens.
        let session = try await acquireSessionLock()
        defer { try? session.close() }
        #expect(try await transaction.recover())
        #expect(jobs.log.last == "verify helper=true")
        #expect(try await !transaction.recover())
    }
}
