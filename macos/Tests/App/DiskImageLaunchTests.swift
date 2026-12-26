import Foundation
import Testing

@testable import TeleportMenuBar

struct DiskImageLaunchTests {
    private let files = FileManager.default
    private let root = URL.temporaryDirectory.appending(path: UUID().uuidString)
    private var source: URL { root.appending(path: "Source.app") }
    private var destination: URL { root.appending(path: "Teleport.app") }
    private var launch: DiskImageLaunch { DiskImageLaunch(source: source, applications: root) }

    @Test func readOnlyVolumesAreBlockedRegardlessOfMountPath() {
        let bundle = URL(filePath: "/tmp/private-mount/Teleport.app")
        #expect(DiskImageLaunch.requiresInstallation(at: bundle, isReadOnly: { _ in true }))
    }

    @Test func writableBuildsRunButAnUnknownVolumeDoesNot() throws {
        defer { try? files.removeItem(at: root) }
        #expect(DiskImageLaunch.requiresInstallation(at: source))
        try files.createDirectory(at: source, withIntermediateDirectories: true)
        #expect(!DiskImageLaunch.requiresInstallation(at: source))
    }

    @Test(arguments: ["Teleport.app", "TeleportRewrite.app"])
    func refusesExistingItems(name: String) async throws {
        defer { try? files.removeItem(at: root) }
        try files.createDirectory(at: root, withIntermediateDirectories: false)
        let conflict = root.appending(path: name)
        try files.createSymbolicLink(atPath: conflict.path, withDestinationPath: "missing")
        await #expect(throws: CocoaError(.fileWriteFileExists)) { try await launch.install() }
        #expect(try files.destinationOfSymbolicLink(atPath: conflict.path) == "missing")
    }

    @Test func unsignedCopyIsNeverPublished() async throws {
        defer { try? files.removeItem(at: root) }
        try files.createDirectory(at: source, withIntermediateDirectories: true)
        await #expect(throws: CocoaError(.fileReadCorruptFile)) { try await launch.install() }
        #expect(!files.fileExists(atPath: destination.path))
    }

    @Test func concurrentInstallsPublishExactlyOneCopyAndKeepTheSource() async throws {
        defer { try? files.removeItem(at: root) }
        try makeSignedApp()
        let successes = await withTaskGroup(of: Bool.self) { group in
            for _ in 0..<4 {
                group.addTask { [launch] in (try? await launch.install()) != nil }
            }
            return await group.reduce(0) { $0 + ($1 ? 1 : 0) }
        }
        #expect(successes == 1)
        #expect(files.contentsEqual(atPath: source.path, andPath: destination.path))
        await #expect(throws: CocoaError(.fileWriteFileExists)) { try await launch.install() }
    }

    private func makeSignedApp() throws {
        let contents = source.appending(path: "Contents")
        let executable = contents.appending(path: "MacOS/mock")
        try files.createDirectory(
            at: executable.deletingLastPathComponent(), withIntermediateDirectories: true)
        let plist = try PropertyListEncoder().encode([
            "CFBundleIdentifier": "local.test.fixture", "CFBundlePackageType": "APPL",
            "CFBundleExecutable": "mock",
        ])
        try plist.write(to: contents.appending(path: "Info.plist"))
        try "#!/bin/sh\nexit 0\n".write(to: executable, atomically: true, encoding: .utf8)
        try files.setAttributes([.posixPermissions: 0o755], ofItemAtPath: executable.path)
        let sign = try Process.run(
            URL(filePath: "/usr/bin/codesign"), arguments: ["-s", "-", source.path])
        sign.waitUntilExit()
        try #require(sign.terminationStatus == 0)
    }
}
