import Foundation
import Network

package struct DaemonStatusClient: Sendable {
    private let path: String
    private let clientVersion: String

    package init(path: String, clientVersion: String) {
        self.path = path
        self.clientVersion = clientVersion
    }

    @concurrent
    package func observe(_ publish: @Sendable (DaemonStatus) async -> Void) async {
        let initialDelay = Duration.milliseconds(250)
        var retryDelay = initialDelay
        while !Task.isCancelled {
            do {
                let (connection, snapshot) = try await open(subscribeAndReadStatus)
                retryDelay = initialDelay
                await publish(.reported(snapshot))
                var latest = snapshot
                while !Task.isCancelled {
                    let frame = try await readFrame(connection)
                    if let update = try frame.stateEvent(), update != latest {
                        latest = update
                        await publish(.reported(update))
                    }
                }
            } catch {
                guard !Task.isCancelled else { return }
                await publish(.unavailable)
                do { try await Task.sleep(for: retryDelay) } catch { return }
                retryDelay = min(retryDelay * 2, .seconds(5))
            }
        }
    }

    @concurrent
    package func listDestinations() async throws -> [Destination] {
        let (_, nodes) = try await open { connection in
            guard case .nodes(let nodes) = try await request(.listNodes, on: connection) else {
                throw StatusProtocolError.unexpectedFrame
            }
            return nodes
        }
        return nodes
    }

    private func open<Value: Sendable>(
        _ read: @escaping @Sendable (NetworkConnection<TCP>) async throws -> Value
    ) async throws -> (NetworkConnection<TCP>, Value) {
        let (failures, signal) = AsyncStream<NWError>.makeStream(bufferingPolicy: .bufferingNewest(1))
        let connection = NetworkConnection(to: .unix(path: path)) { TCP() }
            .onStateUpdate { _, state in
                // Network.framework waits for a missing Unix socket to appear. Retry with a fresh connection.
                if case .waiting(let error) = state { signal.yield(error) }
            }
        defer { signal.finish() }
        let result = try await withThrowingTaskGroup(of: Value.self) { group in
            group.addTask {
                guard case .hello = try await request(.hello, on: connection) else {
                    throw StatusProtocolError.unexpectedFrame
                }
                return try await read(connection)
            }
            group.addTask {
                for await error in failures { throw error }
                throw CancellationError()
            }
            group.addTask {
                try await Task.sleep(for: .seconds(5))
                throw StatusProtocolError.handshakeTimeout
            }
            defer { group.cancelAll() }
            return try await group.next()!
        }
        return (connection, result)
    }

    private func subscribeAndReadStatus(_ connection: NetworkConnection<TCP>) async throws -> ConnectionSnapshot {
        guard case .subscribed = try await request(.subscribe, on: connection),
              case .status(let snapshot) = try await request(.status, on: connection) else {
            throw StatusProtocolError.unexpectedFrame
        }
        return snapshot
    }

    private func request(_ request: StatusRequest, on connection: NetworkConnection<TCP>) async throws -> IncomingFrame.Reply {
        try await connection.send(request.frame(clientVersion: clientVersion))
        while true {
            let frame = try await readFrame(connection)
            if frame.kind == "event", request == .status {
                // Events already delivered before the snapshot are superseded by that snapshot.
                _ = try frame.stateEvent()
                continue
            }
            return try frame.reply(to: request)
        }
    }

    private func readFrame(_ connection: NetworkConnection<TCP>) async throws -> IncomingFrame {
        let prefix = try await connection.receive(exactly: 4).content
        let length = try StatusProtocol.payloadLength(prefix)
        let body = try await connection.receive(exactly: length).content
        guard body.count == length else { throw StatusProtocolError.invalidLength }
        return try JSONDecoder().decode(IncomingFrame.self, from: body)
    }
}
