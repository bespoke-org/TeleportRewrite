import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
struct CommandLineToolTests {
    @Test func developmentBuildCannotInstallASystemWideLink() {
        let tool = CommandLineTool(binary: "/Users/example/Build/Teleport.app/Contents/MacOS/tp")
        #expect(tool.status == .outsideApplications)
    }

    @Test func installAndRemoveOnlyTheLink() async throws {
        let files = FileManager.default
        let folder = URL(filePath: "/private/tmp")
            .appending(path: UUID().uuidString)
        defer { try? files.removeItem(at: folder) }
        try files.createDirectory(at: folder, withIntermediateDirectories: false)
        let binary = folder.appending(path: "Teleport's $(false) tool")
        try files.createSymbolicLink(atPath: binary.path, withDestinationPath: "/bin/echo")
        let directory = folder.appending(path: "bin")
        let tool = CommandLineTool(binary: binary.path, directory: directory.path)
        let link = directory.appending(path: "tp").path
        #expect(tool.status == .available)
        try await withThrowingTaskGroup(of: Void.self) { group in
            for _ in 0..<8 { group.addTask { try await tool.setInstalled(true) } }
            try await group.waitForAll()
        }
        #expect(tool.status == .installed)
        #expect(!tool.busy)
        #expect(try files.destinationOfSymbolicLink(atPath: link) == binary.path)
        try await tool.setInstalled(false)
        #expect(tool.status == .available)
        #expect(throws: Error.self) { try files.destinationOfSymbolicLink(atPath: link) }
        #expect(files.isExecutableFile(atPath: binary.path))
    }

    @Test func protectsExistingFilesAndReplacedLinks() async throws {
        let files = FileManager.default
        let folder = URL(filePath: "/private/tmp")
            .appending(path: UUID().uuidString)
        defer { try? files.removeItem(at: folder) }
        try files.createDirectory(at: folder, withIntermediateDirectories: false)
        let tool = CommandLineTool(binary: "/bin/echo", directory: folder.path)
        let link = folder.appending(path: "tp")
        try "keep".write(to: link, atomically: true, encoding: .utf8)
        await #expect(throws: Error.self) { try await tool.setInstalled(true) }
        #expect(tool.status == .conflict)
        #expect(try String(contentsOf: link, encoding: .utf8) == "keep")
        try files.removeItem(at: link)
        try await tool.setInstalled(true)
        try files.removeItem(at: link)
        try files.createSymbolicLink(atPath: link.path, withDestinationPath: "other")
        await #expect(throws: Error.self) { try await tool.setInstalled(false) }
        #expect(tool.status == .conflict)
        #expect(try files.destinationOfSymbolicLink(atPath: link.path) == "other")
    }
}
