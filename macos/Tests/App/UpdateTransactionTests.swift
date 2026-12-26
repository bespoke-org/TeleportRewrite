import DaemonClient
import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
final class UpdateTransactionTests {
    private final class Jobs: UpdateServices {
        var helper = true
        var fail: String?
        var log: [String] = []
        var verifiedHelper: Bool?
        func verifyRestored(helper: Bool) throws {
            if fail == "verify" { throw UpdateError.unavailable }
            verifiedHelper = helper
        }

        var fields = #""stage":"disconnected""#
        func preflight() throws -> (helper: Bool, status: ConnectionSnapshot) {
            (
                helper,
                try JSONDecoder().decode(ConnectionSnapshot.self, from: Data("{\(fields)}".utf8))
            )
        }
        func stop(_ role: BundledService.Role) throws { try record("stop \(role)") }
        func restore(_ role: BundledService.Role) throws { try record("restore \(role)") }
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
        await #expect(throws: UpdateError.disconnect) {
            try await update.prepare()
        }
        #expect(!update.prepared)
        #expect(jobs.log.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func sessionLockExcludesUpdatesInBothDirections() async throws {
        let fd = open(bundle.path, O_RDONLY | O_DIRECTORY)
        try #require(fd >= 0)
        defer { close(fd) }
        try #require(flock(fd, LOCK_SH | LOCK_NB) == 0)
        let update = transaction
        await #expect(throws: UpdateError.self) {
            try await update.prepare()
        }
        #expect(jobs.log.isEmpty)
        try #require(flock(fd, LOCK_UN) == 0)
        try await update.prepare()
        #expect(flock(fd, LOCK_SH | LOCK_NB) == -1)
        await #expect(throws: UpdateError.busy) { _ = try await transaction.recover() }
        #expect(jobs.log == ["stop userAgent", "stop networkHelper"])
        try await update.cancel()
        #expect(flock(fd, LOCK_SH | LOCK_NB) == 0)
        #expect(jobs.log.suffix(2) == ["restore networkHelper", "restore userAgent"])
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func earlierRecoveryIntentCannotBeReplaced() async throws {
        let earlier = Data("incomplete".utf8)
        try earlier.write(to: receipt)
        await #expect(throws: UpdateError.recovery) {
            try await transaction.prepare()
        }
        await #expect(throws: UpdateError.damaged) {
            _ = try await transaction.recover()
        }
        #expect(try Data(contentsOf: receipt) == earlier)
        try transaction.clearReceipt()
        #expect(try await !transaction.recover())
        #expect(jobs.log.isEmpty)
    }

    @Test func failedUnregisterRestoresBothJobs() async throws {
        jobs.fail = "stop networkHelper"
        await #expect(throws: UpdateError.unavailable) {
            try await transaction.prepare()
        }
        #expect(
            jobs.log == [
                "stop userAgent", "stop networkHelper", "restore networkHelper",
                "restore userAgent",
            ])
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func oldCopyCannotResumeUntilTheInstallerIsGone() async throws {
        jobs.helper = false
        try await transaction.prepare()
        await #expect(throws: UpdateError.recovery) {
            _ = try await transaction.recover(maintenance: true)
        }
        await #expect(throws: UpdateError.installerActive) { _ = try await transaction.recover() }
        #expect(jobs.log == ["stop userAgent"])
        // Simulate an interrupted update from an earlier boot.
        let marker = "dev.bespoke.teleport.updating"
        let previous = UUID().uuidString
        try #require(
            setxattr(bundle.path, marker, previous, previous.utf8.count, 0, XATTR_REPLACE) == 0)
        #expect(try await transaction.recover())
        #expect(jobs.log == ["stop userAgent", "restore userAgent"])
        #expect(jobs.verifiedHelper == false)
        #expect(getxattr(bundle.path, marker, nil, 0, 0, 0) == -1)
    }

    @Test func relaunchRetriesAfterFailedHelperRestoration() async throws {
        try await transaction.prepare()
        try FileManager.default.moveItem(at: bundle, to: root.appending(path: "Old.app"))
        try FileManager.default.createDirectory(at: bundle, withIntermediateDirectories: false)
        jobs.fail = "restore networkHelper"
        await #expect(throws: UpdateError.incomplete) {
            _ = try await transaction.recover()
        }
        #expect(jobs.log.last == "restore userAgent")
        #expect(FileManager.default.fileExists(atPath: receipt.path))
        jobs.fail = "verify"
        await #expect(throws: UpdateError.incomplete) {
            _ = try await transaction.recover()
        }
        #expect(FileManager.default.fileExists(atPath: receipt.path))
        jobs.fail = nil
        // The agent may already be carrying a session by the time the menu reopens.
        let fd = open(bundle.path, O_RDONLY | O_DIRECTORY)
        try #require(fd >= 0)
        defer { close(fd) }
        try #require(flock(fd, LOCK_SH | LOCK_NB) == 0)
        let recovered = try await transaction.recover()
        #expect(recovered)
        #expect(jobs.verifiedHelper == true)
        let repeatLaunch = try await transaction.recover()
        #expect(!repeatLaunch)
    }
}
