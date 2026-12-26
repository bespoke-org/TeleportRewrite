import DaemonClient
import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
struct UpdateTransactionTests {
    private final class Jobs: UpdateServices {
        var helper = true
        var fail: String?
        var log: [String] = []
        var verifiedHelper: Bool?
        func verifyRestored(helper: Bool) throws {
            if fail == "verify" { throw UpdateError.unavailable }
            verifiedHelper = helper
        }

        func preflight() throws -> Bool { helper }
        func stop(_ role: BundledService.Role) throws { try record("stop \(role)") }
        func restore(_ role: BundledService.Role) throws { try record("restore \(role)") }
        private func record(_ event: String) throws {
            log.append(event)
            if event == fail { throw UpdateError.unavailable }
        }
    }

    private let jobs = Jobs()
    private let bundle = URL.temporaryDirectory.appending(path: UUID().uuidString)
    private var receipt: URL { bundle.appending(path: "receipt") }
    private var transaction: UpdateTransaction {
        UpdateTransaction(services: jobs, bundle: bundle, receipt: receipt)
    }

    private func snapshot(_ fields: String = #""stage":"disconnected""#) throws
        -> ConnectionSnapshot
    {
        try JSONDecoder().decode(ConnectionSnapshot.self, from: Data("{\(fields)}".utf8))
    }

    init() throws {
        try FileManager.default.createDirectory(at: bundle, withIntermediateDirectories: false)
    }

    @Test(arguments: [
        #""stage":"connected","mode":"proxy""#, #""stage":"connecting""#,
        #""stage":"waiting_for_network""#, #""stage":"disconnecting""#,
        #""stage":"disconnected","kill_switch":"armed""#,
        #""stage":"disconnected","kill_switch":"unknown""#,
    ])
    func rejectsNonIdleStatus(_ fields: String) async throws {
        defer { try? FileManager.default.removeItem(at: bundle) }
        let update = transaction
        await #expect(throws: UpdateError.disconnect) {
            try await update.prepare(build: "7") { _ in try snapshot(fields) }
        }
        #expect(!update.prepared)
        #expect(jobs.log.isEmpty)
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func sessionLockExcludesUpdatesInBothDirections() async throws {
        defer { try? FileManager.default.removeItem(at: bundle) }
        let fd = open(bundle.path, O_RDONLY | O_DIRECTORY)
        try #require(fd >= 0)
        defer { close(fd) }
        try #require(flock(fd, LOCK_SH | LOCK_NB) == 0)
        let update = transaction
        await #expect(throws: UpdateError.self) {
            try await update.prepare(build: "7") { _ in try snapshot() }
        }
        #expect(jobs.log.isEmpty)
        try #require(flock(fd, LOCK_UN) == 0)
        try await update.prepare(build: "7") { _ in try snapshot() }
        #expect(flock(fd, LOCK_SH | LOCK_NB) == -1)
        #expect(jobs.log == ["stop userAgent", "stop networkHelper"])
        try await update.cancel()
        #expect(flock(fd, LOCK_SH | LOCK_NB) == 0)
        #expect(jobs.log.suffix(2) == ["restore networkHelper", "restore userAgent"])
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func earlierRecoveryIntentCannotBeReplaced() async throws {
        defer { try? FileManager.default.removeItem(at: bundle) }
        let earlier = Data("incomplete".utf8)
        try earlier.write(to: receipt)
        await #expect(throws: UpdateError.recovery) {
            try await transaction.prepare(build: "7") { _ in try snapshot() }
        }
        await #expect(throws: DecodingError.self) {
            _ = try await transaction.recover(build: "8") { true }
        }
        #expect(try Data(contentsOf: receipt) == earlier)
        #expect(jobs.log.isEmpty)
    }

    @Test func failedUnregisterRestoresBothJobs() async throws {
        defer { try? FileManager.default.removeItem(at: bundle) }
        jobs.fail = "stop networkHelper"
        await #expect(throws: UpdateError.unavailable) {
            try await transaction.prepare(build: "7") { _ in try snapshot() }
        }
        #expect(
            jobs.log == [
                "stop userAgent", "stop networkHelper", "restore networkHelper",
                "restore userAgent",
            ])
        #expect(!FileManager.default.fileExists(atPath: receipt.path))
    }

    @Test func interruptedInstallNeedsConfirmationAndNeverAddsAHelper() async throws {
        defer { try? FileManager.default.removeItem(at: bundle) }
        jobs.helper = false
        try await transaction.prepare(build: "7") { _ in try snapshot() }
        let marker = "dev.bespoke.teleport.updating"
        #expect(getxattr(bundle.path, marker, nil, 0, 0, 0) == 0)
        await #expect(throws: UpdateError.recovery) {
            _ = try await transaction.recover(build: "7", maintenance: true) { true }
        }
        await #expect(throws: CancellationError.self) {
            _ = try await transaction.recover(build: "7") { false }
        }
        #expect(jobs.log == ["stop userAgent"])
        let recovered = try await transaction.recover(build: "7") { true }
        #expect(recovered)
        #expect(jobs.log == ["stop userAgent", "restore userAgent"])
        #expect(jobs.verifiedHelper == false)
        #expect(getxattr(bundle.path, marker, nil, 0, 0, 0) == -1)
    }

    @Test func relaunchRetriesAfterFailedHelperRestoration() async throws {
        defer { try? FileManager.default.removeItem(at: bundle) }
        try await transaction.prepare(build: "7") { _ in try snapshot() }
        jobs.fail = "restore networkHelper"
        await #expect(throws: UpdateError.incomplete) {
            _ = try await transaction.recover(build: "8") { false }
        }
        #expect(jobs.log.last == "restore userAgent")
        #expect(FileManager.default.fileExists(atPath: receipt.path))
        jobs.fail = "verify"
        await #expect(throws: UpdateError.incomplete) {
            _ = try await transaction.recover(build: "8") { false }
        }
        #expect(FileManager.default.fileExists(atPath: receipt.path))
        jobs.fail = nil
        // The agent may already be carrying a session by the time the menu reopens.
        let fd = open(bundle.path, O_RDONLY | O_DIRECTORY)
        try #require(fd >= 0)
        defer { close(fd) }
        try #require(flock(fd, LOCK_SH | LOCK_NB) == 0)
        let recovered = try await transaction.recover(build: "8") { false }
        #expect(recovered)
        #expect(jobs.verifiedHelper == true)
        let repeatLaunch = try await transaction.recover(build: "8") { false }
        #expect(!repeatLaunch)
    }
}
