import Foundation
import Observation

@Observable
final class CommandLineTool {
    enum Status { case available, installed, conflict, missing, outsideApplications }

    nonisolated private static let systemDirectory = "/usr/local/bin"
    private let binary: String
    private let directory: String
    private(set) var status = Status.missing
    private(set) var busy = false

    init(
        binary: String = Bundle.main.bundleURL.appending(path: "Contents/MacOS/tp").path,
        directory: String = CommandLineTool.systemDirectory
    ) {
        self.binary = binary
        self.directory = directory
        refresh()
    }

    func refresh() {
        let files = FileManager.default
        if directory == Self.systemDirectory && !binary.hasPrefix("/Applications/") {
            status = .outsideApplications
            return
        }
        let path = directory + "/tp"
        if let target = try? files.destinationOfSymbolicLink(atPath: path) {
            status = target == binary ? .installed : .conflict
        } else if files.fileExists(atPath: path) {
            status = .conflict
        } else {
            status = files.isExecutableFile(atPath: binary) ? .available : .missing
        }
    }

    func setInstalled(_ install: Bool) async throws {
        guard !busy else { return }
        refresh()
        if status == (install ? .installed : .available) { return }
        guard status == (install ? .available : .installed) else {
            throw CocoaError(.fileWriteFileExists)
        }
        busy = true
        defer {
            refresh()
            busy = false
        }
        try await Self.change(install: install, binary: binary, directory: directory)
    }

    // Only the link operation needs approval. Never run the bundled executable as root.
    @concurrent
    private static func change(install: Bool, binary: String, directory: String) async throws {
        // Check the destination again after any authorization prompt. Pin the working
        // directory and refuse a redirected /usr/local/bin or an existing item.
        let script = #"""
            set -eu
            dir=$1
            binary=$2
            if [ "$3" = install ]; then
                [ -f "$binary" ] && [ -x "$binary" ] || exit 1
                [ ! -L "${dir%/*}" ] || exit 1
                /bin/mkdir -p "$dir"
            fi
            cd -P "$dir"
            [ "$PWD" = "$dir" ] || exit 1
            if [ "$3" = install ]; then
                [ ! -e tp ] && [ ! -L tp ] || exit 1
                /bin/ln -sh "$binary" tp
            else
                [ -L tp ] && [ "$(/usr/bin/readlink -n tp; echo .)" = "$binary." ] || exit 1
                /bin/unlink tp
            fi
            """#
        let runner = """
            on run argv
                set cmd to "/bin/sh -c " & quoted form of item 1 of argv & " sh " & ¬
                    quoted form of item 2 of argv & " " & quoted form of item 3 of argv & ¬
                    " " & quoted form of item 4 of argv
                try
                    if item 5 of argv is "admin" then
                        do shell script cmd with administrator privileges
                    else
                        do shell script cmd
                    end if
                on error number -128
                    return "cancelled"
                end try
            end run
            """
        let process = Process()
        process.executableURL = URL(filePath: "/usr/bin/osascript")
        let needsApproval =
            directory == systemDirectory
            && !FileManager.default.isWritableFile(atPath: directory)
        process.arguments = [
            "-e", runner, script, directory, binary, install ? "install" : "uninstall",
            needsApproval ? "admin" : "user",
        ]
        let output = Pipe()
        process.standardOutput = output
        try process.run()
        process.waitUntilExit()
        guard process.terminationStatus == 0 else { throw CocoaError(.fileWriteUnknown) }
        let result = output.fileHandleForReading.readDataToEndOfFile()
        if String(decoding: result, as: UTF8.self).hasPrefix("cancelled") {
            throw CancellationError()
        }
    }
}
