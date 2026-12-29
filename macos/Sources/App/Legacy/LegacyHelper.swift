import AppKit
import CryptoKit
import Darwin
import Foundation

nonisolated enum LegacyHelper {
    enum Failure: LocalizedError, Equatable {
        case busy, recovery, unknown, partial

        var errorDescription: String? {
            switch self {
            case .busy: "Disconnect and quit the original Teleport and stop Xray before continuing."
            case .recovery:
                "Open the original Teleport to restore its tunnel or proxy settings, then disconnect and quit."
            case .partial: "Removal of the original network helper was interrupted."
            case .unknown:
                "Teleport couldn't confirm the original installation is idle and intact. Check the original app before trying again."
            }
        }
    }

    private static let label = "dev.x.teleport.PrivilegedHelper"
    private static let plist = "/Library/LaunchDaemons/\(label).plist"
    private static let tools = "/Library/PrivilegedHelperTools"
    private static let helper = "\(tools)/\(label)"
    private static let manifest = "\(tools)/dev.x.teleport.installation.json"
    private static let support = URL.applicationSupportDirectory.appending(path: "teleport")
    // pgrep can see a truncated command name. The KeepAlive helper itself is not a tunnel.
    static let clients = #"^(Teleport|xray|dev\.x\.teleport\.x.*)$"#
    private static let records = [
        "system-proxy-snapshot.json", "xray-tun-session.json", "xray-tun.pid",
        "xray-tun-config.json", "xray-tun-config.json.pending", "xray-tun-protected-host",
        "xray-tun-protected-gateways", "xray-tun-protected-dns", "leak-guard.pf",
        "leak-guard.token",
    ]

    static var installed: Bool {
        isInstalled { path in
            var info = stat()
            return lstat(path, &info) == 0 && info.st_mode & S_IFMT == S_IFREG
        }
    }

    static func isInstalled(hasFile: (String) -> Bool) -> Bool {
        hasFile(plist) || hasFile(helper)
    }

    // Don't contact the old XPC service. Starting it can release a stale PF guard.
    static func requireIdle() throws {
        let apps = NSRunningApplication.runningApplications(withBundleIdentifier: "dev.x.teleport")
        let probe = Process()
        probe.executableURL = URL(filePath: "/usr/bin/pgrep")
        probe.arguments = ["-ai", clients]
        probe.standardOutput = FileHandle.nullDevice
        probe.standardError = FileHandle.nullDevice
        guard (try? probe.run()) != nil else { throw Failure.unknown }
        probe.waitUntilExit()
        guard probe.terminationReason == .exit else { throw Failure.unknown }
        try requireIdle(
            at: support, appRunning: !apps.isEmpty, processStatus: probe.terminationStatus)
    }

    static func requireIdle(at directory: URL, appRunning: Bool, processStatus: Int32) throws {
        guard !appRunning, processStatus != 0 else { throw Failure.busy }
        guard processStatus == 1 else { throw Failure.unknown }
        let fd = open(directory.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC)
        guard fd >= 0 else {
            if errno == ENOENT { return }
            throw Failure.unknown
        }
        defer { close(fd) }
        var info = stat()
        for name in records {
            guard fstatat(fd, name, &info, AT_SYMLINK_NOFOLLOW) == -1, errno == ENOENT else {
                throw Failure.recovery
            }
        }
    }

    static let runner = """
        on run argv
            set cmd to "/usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin LC_ALL=C /bin/sh -c " & ¬
                quoted form of item 1 of argv & " sh " & quoted form of item 2 of argv
            try
                do shell script cmd with administrator privileges with prompt "Remove the original Teleport privileged helper?"
            on error errMessage number errCode
                if errCode is -128 then return "cancelled"
                if errCode is 73 then return "partial"
                return "failed"
            end try
            return "removed"
        end run
        """

    @concurrent
    static func remove() async throws {
        guard getuid() != 0, geteuid() == getuid() else { throw Failure.unknown }
        try requireIdle()
        let script = try removalScript(
            plistData: readPolicy(plist), manifestData: readPolicy(manifest))
        let process = Process()
        process.executableURL = URL(filePath: "/usr/bin/osascript")
        process.arguments = ["-e", runner, script, support.path]
        let output = Pipe()
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        try Task.checkCancellation()
        guard (try? process.run()) != nil else { throw Failure.unknown }
        process.waitUntilExit()
        guard process.terminationReason == .exit, process.terminationStatus == 0 else {
            throw Failure.unknown
        }
        let result = output.fileHandleForReading.readDataToEndOfFile()
        if result == Data("partial\n".utf8) { throw Failure.partial }
        if result == Data("cancelled\n".utf8) { throw CancellationError() }
        guard result == Data("removed\n".utf8) else { throw Failure.unknown }
    }

    private static func readPolicy(_ path: String) throws -> Data {
        let fd = open(path, O_RDONLY | O_NOFOLLOW_ANY | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { throw Failure.unknown }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_uid == 0, info.st_mode & S_IFMT == S_IFREG,
            info.st_mode & 0o022 == 0, (1...4096).contains(info.st_size),
            let data = try? file.read(upToCount: 4097), data.count == info.st_size
        else { throw Failure.unknown }
        return data
    }

    // Only v13's installation manifest, launcher and recovery layout are known here.
    private struct Manifest: Decodable {
        let helperVersion: String
        let helperCDHashes: [String]
        let appCDHashes: [String]
        let xraySHA256: String
    }

    // Recheck after the prompt as the original user, never as root. The support path
    // is a positional argument, not shell source. Only fixed marker names appear here.
    static let userCheck = #"""
        [ ! -L "$1" ]
        if [ -d "$1" ]; then
            pending=$(find "$1" -mindepth 1 -maxdepth 1 \( \#(records.map { "-iname " + $0 }.joined(separator: " -o ")) \) -print)
        else
            pending=$(find "${1%/*}" -maxdepth 1 -iname teleport -print)
        fi
        [ -z "$pending" ]
        """#

    // v13 rotates the tunnel log once. An empty PF anchor may outlive its last rule.
    // pfctl can report a failed query on stderr and still exit successfully.
    static let helperStateCheck = #"""
        pending=$(find "$state" -mindepth 1 -maxdepth 1 ! \( -type f \( -name helper.log \
            -o -name 'helper.log.[123]' -o -name xray-tun.log -o -name xray-tun.log.1 \
            -o -name xray-tun-control.log -o -name diagnostics-state-dumps \) \) -print)
        [ -z "$pending" ]
        for kind in Anchors rules nat Tables; do
            result=$(pfctl -q -a com.apple/dev.x.teleport -s "$kind" 2>&1)
            if [ "$kind" = Anchors ] && [ "$result" = "Anchor 'com.apple/dev.x.teleport' not found." ]; then
                break
            fi
            [ -z "$result" ]
        done
        """#

    static func removalScript(plistData: Data, manifestData: Data) throws -> String {
        let log = "/var/log/teleport-privileged-helper.log"
        let expected: NSDictionary = [
            "Label": label, "ProgramArguments": [helper],
            "MachServices": ["dev.x.teleport.helper": true],
            "RunAtLoad": true, "KeepAlive": true, "StandardOutPath": log, "StandardErrorPath": log,
        ]
        guard
            let job = try? PropertyListSerialization.propertyList(from: plistData, format: nil)
                as? NSDictionary,
            job == expected,
            let policy = try? JSONDecoder().decode(Manifest.self, from: manifestData),
            policy.helperVersion == "13", policy.xraySHA256.wholeMatch(of: /[0-9a-f]{64}/) != nil,
            [policy.helperCDHashes, policy.appCDHashes].allSatisfy({ hashes in
                (1...2).contains(hashes.count) && Set(hashes).count == hashes.count
                    && hashes.allSatisfy { $0.wholeMatch(of: /[0-9a-f]{40}/) != nil }
            })
        else { throw Failure.unknown }
        let requirement = policy.helperCDHashes.map { "cdhash H\"\($0)\"" }.joined(
            separator: " or ")
        func digest(_ data: Data) -> String {
            SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
        }
        return #"""
            set -eu
            exec >/dev/null 2>&1
            cd /
            job=system/\#(label)
            plist=\#(plist)
            helper=\#(helper)
            runtime=\#(tools)/dev.x.teleport.xray
            manifest=\#(manifest)
            state=/private/var/db/dev.x.teleport
            user_state=$1
            check_file() {
                [ "$(stat -f '%u:%Sp:%l' "$1")" = "0:$2:1" ]
                hash=$(shasum -a 256 "$1")
                [ "${hash%% *}" = "$3" ]
            }
            check_install() {
                for dir in /Library /Library/LaunchDaemons \#(tools) /private /private/var /private/var/db; do
                    mode=$(stat -f '%u:%Sp' "$dir")
                    case "$dir:$mode" in
                        *:0:drwxr-xr-x|\#(tools):0:drwxr-xr-t) ;;
                        *) exit 1 ;;
                    esac
                done
                check_file "$plist" -rw-r--r-- \#(digest(plistData))
                check_file "$manifest" -rw-r--r-- \#(digest(manifestData))
                check_file "$runtime" -rwxr-xr-x \#(policy.xraySHA256)
                [ "$(stat -f '%u:%Sp:%l' "$helper")" = '0:-rwxr-xr-x:1' ]
                codesign --verify --strict --all-architectures '-R=\#(requirement)' "$helper"
            }
            no_process() {
                if pgrep -ai "$1"; then exit 1; else [ "$?" = 1 ]; fi
            }
            check_idle() {
                /usr/bin/sudo -n -u '#\#(getuid())' /bin/sh -eu -c '\#(userCheck)' sh "$user_state"
                [ "$(stat -f '%u:%Sp' "$state")" = '0:drwx------' ]
                \#(helperStateCheck)
                no_process '\#(clients)'
            }
            require_unloaded() {
                if launchctl print "$job"; then exit 1; else [ "$?" = 113 ]; fi
                no_process '^dev\.x\.teleport\.P.*$'
            }
            check_install
            if loaded=$(launchctl print "$job"); then
                printf '%s\n' "$loaded" | awk -v p="$plist" -v h="$helper" '
                    $1 == "path" && $2 == "=" && $3 == p && NF == 3 { path++ }
                    $1 == "program" && $2 == "=" && $3 == h && NF == 3 { program++ }
                    END { exit !(path == 1 && program == 1) }'
                check_idle
                trap 'exit 73' EXIT
                launchctl bootout "$job"
            else
                [ "$?" = 113 ]
            fi
            check_install
            require_unloaded
            check_idle
            trap 'exit 73' EXIT
            /bin/unlink "$plist"
            /bin/unlink "$helper"
            /bin/unlink "$runtime"
            /bin/unlink "$manifest"
            trap - EXIT
            """#
    }
}
