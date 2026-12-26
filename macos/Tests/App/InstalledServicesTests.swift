import Foundation
import Testing

@testable import TeleportMenuBar

struct InstalledServicesTests {
    @Test func recoveryRequiresAnExecutableXrayEvenWithoutAHelper() throws {
        let bundle = URL.temporaryDirectory.appending(path: UUID().uuidString)
        let bin = bundle.appending(path: "Contents/MacOS")
        try FileManager.default.createDirectory(at: bin, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: bundle) }
        let xray = bin.appending(path: "xray")
        #expect(throws: UpdateError.unavailable) {
            try InstalledServices.requireXray(in: bundle)
        }
        try Data().write(to: xray)
        #expect(throws: UpdateError.unavailable) {
            try InstalledServices.requireXray(in: bundle)
        }
        try #require(chmod(xray.path, 0o700) == 0)
        try InstalledServices.requireXray(in: bundle)
    }

    @Test func onlyTheHelperCanBeAbsent() throws {
        try InstalledServices.validate(.userAgent, state: .enabled, job: 0)
        try InstalledServices.validate(.networkHelper, state: .enabled, job: 0)
        try InstalledServices.validate(.networkHelper, state: nil, job: 113)
        #expect(throws: UpdateError.unavailable) {
            try InstalledServices.validate(.userAgent, state: nil, job: 113)
        }
    }

    @Test(arguments: [BundledService.Role.userAgent, .networkHelper])
    func rejectsUnverifiedServices(_ role: BundledService.Role) {
        for (state, job): (AgentState?, Int32) in [
            (nil, 0), (.enabled, 113), (.failed, 113), (nil, 1), (.enabled, 1),
        ] {
            #expect(throws: UpdateError.unavailable) {
                try InstalledServices.validate(role, state: state, job: job)
            }
        }
        for job: Int32 in [0, 113] {
            #expect(throws: UpdateError.approval) {
                try InstalledServices.validate(role, state: .requiresApproval, job: job)
            }
        }
    }

    @Test(arguments: [false, true])
    func anyRecoveryRecordBlocksTheUpdate(customDataHome: Bool) throws {
        let files = FileManager.default
        let home = files.temporaryDirectory.appending(path: UUID().uuidString)
        let data = home.appending(path: customDataHome ? "Custom Data" : ".local/share")
        let daemon = data.appending(path: "teleport")
        try files.createDirectory(at: daemon, withIntermediateDirectories: true)
        defer { try? files.removeItem(at: home) }
        let helper = home.appending(path: "helper-session.json")
        let filter = home.appending(path: "teleport-kill-switch")
        func check() throws {
            try InstalledServices.requireNoRecovery(
                dataHome: customDataHome ? data.path : "", home: home.path,
                helperRecord: helper.path, filterRecord: filter.path)
        }

        try check()
        for record in [
            daemon.appending(path: "tun-session.json"), daemon.appending(path: "kill-switch.json"),
            helper, filter,
        ] {
            try Data().write(to: record)
            #expect(throws: UpdateError.disconnect) { try check() }
            try files.removeItem(at: record)
        }
        try files.createSymbolicLink(at: helper, withDestinationURL: filter)
        #expect(throws: UpdateError.disconnect) { try check() }
    }

    @Test func invalidDataDirectoryIsNotEvidenceOfCleanup() throws {
        let file = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString)
        try Data().write(to: file)
        defer { try? FileManager.default.removeItem(at: file) }
        for path in ["relative", file.path] {
            #expect(throws: UpdateError.disconnect) {
                try InstalledServices.requireNoRecovery(
                    dataHome: path, home: file.path, helperRecord: file.path + ".helper",
                    filterRecord: file.path + ".filter")
            }
        }
    }
}
