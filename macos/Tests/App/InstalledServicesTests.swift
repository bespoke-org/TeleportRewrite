import Foundation
import Testing

@testable import TeleportMenuBar

struct InstalledServicesTests {
    @Test func onlyRepairAnOwnedJobThatFailedToSpawn() {
        let failed = """
            parent bundle identifier = dev.bespoke.teleport.menubar
            last exit code = 78: EX_CONFIG
            job state = spawn failed
            """
        #expect(InstalledServices.failedToLaunch(failed))
        for other in [
            "", failed + "\n\tpid = 42", failed + "\nstate = running",
            failed.replacing("78:", with: "1:"), failed.replacing("menubar", with: "menubar.test"),
            failed.replacing("spawn failed", with: "exited"),
        ] {
            #expect(!InstalledServices.failedToLaunch(other))
        }
    }

    @Test func inAppReplacementNeedsWriteAccessToTheParentDirectory() throws {
        let parent = URL.temporaryDirectory.appending(path: UUID().uuidString)
        let bundle = parent.appending(path: "Teleport.app")
        try FileManager.default.createDirectory(at: bundle, withIntermediateDirectories: true)
        defer {
            _ = chmod(parent.path, 0o700)
            try? FileManager.default.removeItem(at: parent)
        }
        try InstalledServices.requireWritableInstallation(bundle)
        try #require(chmod(parent.path, 0o500) == 0)
        #expect(throws: UpdateError.notWritable) {
            try InstalledServices.requireWritableInstallation(bundle)
        }
    }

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

    @Test(arguments: [BundledService.Role.userAgent, .networkHelper])
    func registrationMustMatchLaunchd(_ role: BundledService.Role) throws {
        func check(_ state: AgentState?, _ job: Int32) throws {
            try InstalledServices.validate(role, state: state, job: job)
        }
        try check(.enabled, 0)
        if role == .networkHelper {
            try check(nil, 113)
        } else {
            #expect(throws: UpdateError.unavailable) { try check(nil, 113) }
        }
        for (state, job): (AgentState?, Int32) in [
            (nil, 0), (.enabled, 113), (.failed, 113), (nil, 1), (.enabled, 1),
        ] {
            #expect(throws: UpdateError.unavailable) { try check(state, job) }
        }
        for job: Int32 in [0, 113] {
            #expect(throws: UpdateError.approval) { try check(.requiresApproval, job) }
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
        func check(_ path: String? = nil) throws {
            let checked = try InstalledServices.requireNoRecovery(
                dataHome: path ?? (customDataHome ? data.path : ""), home: home.path,
                helperRecord: helper.path, filterRecord: filter.path)
            #expect(checked == daemon.path)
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
        #expect(throws: UpdateError.disconnect) { try check("relative") }
        try Data().write(to: data.appending(path: "not-a-directory"))
        #expect(throws: UpdateError.disconnect) { try check(data.path + "/not-a-directory") }
        try files.createSymbolicLink(at: helper, withDestinationURL: filter)
        #expect(throws: UpdateError.disconnect) { try check() }
    }
}
