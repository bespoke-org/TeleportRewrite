import Foundation
import Testing

@testable import TeleportMenuBar

struct LegacyHelperTests {
    private let label = "dev.x.teleport.PrivilegedHelper"
    private let helper = "/Library/PrivilegedHelperTools/dev.x.teleport.PrivilegedHelper"
    private let job = "/Library/LaunchDaemons/dev.x.teleport.PrivilegedHelper.plist"
    private let folder = URL(filePath: "/private/tmp").appending(path: UUID().uuidString)

    @Test func detectsOnlyTheOldPlistOrExecutable() {
        #expect(LegacyHelper.isInstalled { $0 == job })
        #expect(LegacyHelper.isInstalled { $0 == helper })
        let unrelated = [
            "/Library/PrivilegedHelperTools/dev.x.teleport.installation.json",
            "/Library/PrivilegedHelperTools/dev.x.teleport.xray",
            "/Library/LaunchDaemons/dev.bespoke.teleport.helper.plist",
        ]
        #expect(!LegacyHelper.isInstalled(hasFile: unrelated.contains))
    }

    @Test func processCheckIgnoresKeepAliveAndRecognizesTruncatedRuntime() {
        func matches(_ name: String) -> Bool {
            name.range(of: LegacyHelper.clients, options: [.regularExpression, .caseInsensitive])
                != nil
        }
        #expect(matches("Teleport"))
        #expect(matches("xray"))
        #expect(matches("dev.x.teleport.xray"))
        #expect(matches("dev.x.teleport.x"))
        #expect(!matches(label))
        #expect(!matches("TeleportMenuBar"))
        #expect(!matches("tp-helperd"))
    }

    @Test func activeOrUnknownCannotPassPreflight() throws {
        typealias Failure = LegacyHelper.Failure
        #expect(throws: Failure.busy) {
            try LegacyHelper.requireIdle(at: folder, appRunning: true, processStatus: 1)
        }
        #expect(throws: Failure.busy) {
            try LegacyHelper.requireIdle(at: folder, appRunning: false, processStatus: 0)
        }
        for status: Int32 in [2, 3, 127] {
            #expect(throws: Failure.unknown) {
                try LegacyHelper.requireIdle(at: folder, appRunning: false, processStatus: status)
            }
        }
    }

    @Test func missingSupportFolderIsNotTheSameAsADanglingLink() throws {
        try LegacyHelper.requireIdle(at: folder, appRunning: false, processStatus: 1)
        try FileManager.default.createSymbolicLink(
            atPath: folder.path, withDestinationPath: "missing")
        defer { try? FileManager.default.removeItem(at: folder) }
        #expect(throws: LegacyHelper.Failure.unknown) {
            try LegacyHelper.requireIdle(at: folder, appRunning: false, processStatus: 1)
        }
    }

    @Test(arguments: [
        "system-proxy-snapshot.json", "xray-tun-session.json", "xray-tun.pid",
        "xray-tun-config.json", "xray-tun-config.json.pending", "xray-tun-protected-host",
        "xray-tun-protected-gateways", "xray-tun-protected-dns", "leak-guard.pf",
        "leak-guard.token",
    ])
    func evenDanglingRecoveryMarkersBlockRemoval(_ marker: String) throws {
        let files = FileManager.default
        try files.createDirectory(at: folder, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: folder) }
        try LegacyHelper.requireIdle(at: folder, appRunning: false, processStatus: 1)
        let path = folder.appending(path: marker).path
        try files.createSymbolicLink(atPath: path, withDestinationPath: "missing")
        #expect(throws: LegacyHelper.Failure.recovery) {
            try LegacyHelper.requireIdle(at: folder, appRunning: false, processStatus: 1)
        }
        #expect(try files.destinationOfSymbolicLink(atPath: path) == "missing")
    }

    private func script(jobChanges: [String: Any] = [:], policyChanges: [String: Any] = [:]) throws
        -> String
    {
        let log = "/var/log/teleport-privileged-helper.log"
        var plist: [String: Any] = [
            "Label": label, "ProgramArguments": [helper],
            "MachServices": ["dev.x.teleport.helper": true],
            "KeepAlive": true, "RunAtLoad": true, "StandardOutPath": log, "StandardErrorPath": log,
        ]
        var manifest: [String: Any] = [
            "helperVersion": "13", "appCDHashes": [String(repeating: "a", count: 40)],
            "helperCDHashes": [String(repeating: "b", count: 40)],
            "xraySHA256": String(repeating: "c", count: 64),
        ]
        plist.merge(jobChanges) { _, value in value }
        manifest.merge(policyChanges) { _, value in value }
        return try LegacyHelper.removalScript(
            plistData: PropertyListSerialization.data(
                fromPropertyList: plist, format: .xml, options: 0),
            manifestData: JSONSerialization.data(withJSONObject: manifest))
    }

    @Test func refusesUnrecognizedInstallsBeforeApproval() {
        for changes: [String: Any] in [
            ["Label": "dev.bespoke.teleport.helper"], ["Program": "/other"],
            ["ProgramArguments": [helper, "unexpected"]], ["KeepAlive": false],
        ] {
            #expect(throws: LegacyHelper.Failure.unknown) { try script(jobChanges: changes) }
        }
        for changes: [String: Any] in [
            ["helperVersion": "12"], ["appCDHashes": [String]()], ["xraySHA256": "bad"],
            ["helperCDHashes": [String(repeating: "'", count: 40)]],
        ] {
            #expect(throws: LegacyHelper.Failure.unknown) { try script(policyChanges: changes) }
        }
    }

    private func shellStatus(_ arguments: [String]) throws -> Int32 {
        let shell = Process()
        shell.executableURL = URL(filePath: "/bin/sh")
        shell.environment = ["PATH": "/usr/bin:/bin"]
        shell.arguments = arguments
        try shell.run()
        shell.waitUntilExit()
        try #require(shell.terminationReason == .exit)
        return shell.terminationStatus
    }

    @Test func postPromptCheckRunsOnlyOnSyntheticUserState() throws {
        let files = FileManager.default
        let support = folder.appending(path: "Test's Support").appending(path: "teleport")
        try files.createDirectory(
            at: support.deletingLastPathComponent(), withIntermediateDirectories: true)
        defer { try? files.removeItem(at: folder) }
        func status() throws -> Int32 {
            try shellStatus(["-eu", "-c", LegacyHelper.userCheck, "sh", support.path])
        }
        #expect(try status() == 0)
        try files.createSymbolicLink(atPath: support.path, withDestinationPath: "missing")
        #expect(try status() != 0)
        try files.removeItem(at: support)
        try files.createDirectory(at: support, withIntermediateDirectories: false)
        #expect(try status() == 0)
        try files.createSymbolicLink(
            atPath: support.appending(path: "system-proxy-snapshot.json").path,
            withDestinationPath: "missing")
        #expect(try status() != 0)
    }

    // Run only the read-only check, with a temporary directory and a fake pfctl.
    private func helperStatus(_ response: String = "empty") throws -> Int32 {
        let stub = #"""
            state=$1
            response=$2
            pfctl() {
                case "$response" in
                    "missing-$5"|"missing-failed-$5")
                        echo "Anchor 'com.apple/dev.x.teleport' not found." >&2
                        [ "$response" = "missing-$5" ] ;;
                    "$5") echo active ;;
                    "error-$5") echo 'pfctl: query failed' >&2 ;;
                    "failed-$5") return 1 ;;
                esac
            }
            """#
        return try shellStatus([
            "-eu", "-c", stub + "\n" + LegacyHelper.helperStateCheck, "sh", folder.path, response,
        ])
    }

    @Test func acceptsOnlyARegularRotatedTunnelLog() throws {
        let files = FileManager.default
        try files.createDirectory(at: folder, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: folder) }
        let log = folder.appending(path: "xray-tun.log.1")
        let fixture = Data("fixture".utf8)
        try fixture.write(to: log)
        #expect(try helperStatus() == 0)
        #expect(try Data(contentsOf: log) == fixture)
        try files.removeItem(at: log)
        try files.createSymbolicLink(atPath: log.path, withDestinationPath: "missing")
        #expect(try helperStatus() != 0)
    }

    @Test(arguments: ["xray-tun.log.2", "xray-tun.pid", "leak-guard.token", "leak-guard.pf"])
    func unexpectedHelperStateBlocksRemoval(_ name: String) throws {
        let files = FileManager.default
        try files.createDirectory(at: folder, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: folder) }
        try Data().write(to: folder.appending(path: name))
        #expect(try helperStatus() != 0)
    }

    @Test func requiresAnEmptyReadableFirewallAnchor() throws {
        let files = FileManager.default
        try files.createDirectory(at: folder, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: folder) }
        #expect(try helperStatus() == 0)
        #expect(try helperStatus("missing-Anchors") == 0)
        #expect(try helperStatus("missing-failed-Anchors") != 0)
        #expect(try helperStatus("missing-rules") != 0)
        for kind in ["Anchors", "rules", "nat", "Tables"] {
            for response in [kind, "error-\(kind)", "failed-\(kind)"] {
                #expect(try helperStatus(response) != 0, "Response: \(response)")
            }
        }
    }

    @Test func administratorPromptCompilesWithoutRunningIt() throws {
        let output = folder.appendingPathExtension("scpt")
        defer { try? FileManager.default.removeItem(at: output) }
        let compiler = Process()
        compiler.executableURL = URL(filePath: "/usr/bin/osacompile")
        compiler.arguments = ["-o", output.path, "-e", LegacyHelper.runner]
        try compiler.run()
        compiler.waitUntilExit()
        #expect(compiler.terminationStatus == 0)
    }

    // Parse the administrator plan with -n. Never run it, even against fixtures.
    @Test func authorizedPlanRechecksIdleAndLeavesRecoveryAndLogsAlone() throws {
        let plan = try script()
        let lines = plan.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) }
        #expect(lines.first == "set -eu")
        #expect(lines.contains("job=system/\(label)"))
        #expect(lines.contains("plist=\(job)"))
        #expect(lines.contains("helper=\(helper)"))
        #expect(lines.contains("runtime=/Library/PrivilegedHelperTools/dev.x.teleport.xray"))
        #expect(
            lines.contains(
                "manifest=/Library/PrivilegedHelperTools/dev.x.teleport.installation.json"))
        #expect(
            lines.filter { $0.contains("pfctl") } == [
                #"result=$(pfctl -q -a com.apple/dev.x.teleport -s "$kind" 2>&1)"#
            ])
        #expect(!plan.contains("dev.bespoke"))
        #expect(!plan.contains("rm "))
        #expect(!plan.contains("|| true"))
        #expect(plan.contains(LegacyHelper.helperStateCheck))
        #expect(plan.contains(#"find "$state" -mindepth 1 -maxdepth 1 ! \( -type f"#))
        #expect(plan.contains("/Library/PrivilegedHelperTools:0:drwxr-xr-t"))
        #expect(
            plan.contains(
                "/usr/bin/sudo -n -u '#\(getuid())' /bin/sh -eu -c '\(LegacyHelper.userCheck)'"))
        #expect(try shellStatus(["-n", "-c", plan]) == 0)
        #expect(
            lines.filter {
                $0 == "check_idle" || $0 == "check_install" || $0 == "require_unloaded"
                    || $0.contains("bootout") || $0.contains("unlink")
            } == [
                "check_install", "check_idle", "launchctl bootout \"$job\"", "check_install",
                "require_unloaded",
                "check_idle", "/bin/unlink \"$plist\"", "/bin/unlink \"$helper\"",
                "/bin/unlink \"$runtime\"", "/bin/unlink \"$manifest\"",
            ])
    }
}
