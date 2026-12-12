import DaemonClient
import Foundation
import Testing

struct DaemonIntegrationTests {
    // The Rust daemon reads only the fixture in this directory. No system service or TUN is
    // involved.
    @Test(
        .enabled(
            if: ProcessInfo.processInfo.environment["TP_TEST_DAEMON"] != nil,
            "Run just test-integration"),
        .timeLimit(.minutes(1)))
    func savesDestinationThroughRustDaemon() async throws {
        let directory = URL(
            filePath: "/tmp/tp-ipc-\(UUID().uuidString)", directoryHint: .isDirectory)
        let socket = directory.appending(path: "daemon.sock").path
        try FileManager.default.createDirectory(
            at: directory, withIntermediateDirectories: false,
            attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: directory) }

        let fixture =
            "vless://11111111-1111-1111-1111-111111111111@127.0.0.1:443?encryption=none#Local"
        try fixture.write(
            to: directory.appending(path: "subscription.txt"), atomically: true, encoding: .utf8)

        let daemon = Process()
        let binary = try #require(ProcessInfo.processInfo.environment["TP_TEST_DAEMON"])
        daemon.executableURL = URL(filePath: binary)
        daemon.arguments = ["--socket", socket, "--state-dir", directory.path]
        try daemon.run()
        defer {
            if daemon.isRunning { daemon.terminate() }
            daemon.waitUntilExit()
        }

        // Subscribe before reading the snapshot, just as the menu bar does on launch.
        let client = DaemonClient(path: socket, clientVersion: "integration-test")
        let (updates, output) = AsyncStream<DaemonStatus>.makeStream()
        let observation = Task { await client.observe { output.yield($0) } }
        defer { observation.cancel() }

        let status = try #require(await updates.first(where: { $0.isAvailable }))
        #expect(status.stage == .disconnected)

        let list = try await client.destinationList()
        #expect(list.savedNodeID == nil)
        #expect(list.nodes.map(\.name) == ["Local"])
        let node = try #require(list.nodes.first)
        #expect(node.source?.id == "local")
        #expect(node.protocol == "vless")
        #expect(node.endpoint == "127.0.0.1:443")
        try await client.submit(.save(node.id))
        #expect(try await client.destinationList().savedNodeID == node.id)
    }
}
