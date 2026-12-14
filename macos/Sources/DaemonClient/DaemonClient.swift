import Foundation
import Network

package struct DaemonClient: Sendable {
    private let path: String
    private let clientVersion: String

    package init(path: String, clientVersion: String) {
        self.path = path
        self.clientVersion = clientVersion
    }

    @concurrent
    package func observe(
        onProbe: @Sendable (ProbeResult) async -> Void = { _ in },
        _ publish: @Sendable (DaemonStatus) async -> Void
    ) async {
        let initialDelay = Duration.milliseconds(250)
        var retryDelay = initialDelay
        subscribe: while !Task.isCancelled {
            do {
                let (connection, snapshot) = try await open(subscribeAndReadStatus)
                retryDelay = initialDelay
                await publish(.reported(snapshot))
                var latest = snapshot
                while !Task.isCancelled {
                    let frame = try await readFrame(connection)
                    switch try frame.subscriptionEvent() {
                    case .probe(let result): await onProbe(result)
                    case .errorNotice:
                        // Notices have no request ID. Refresh the snapshot in case the
                        // final state was missed, leaving any pending command alone.
                        continue subscribe
                    case .state(let update) where update != latest:
                        latest = update
                        await publish(.reported(update))
                    default: break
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
    package func refreshProbes(_ ids: [String]) async throws -> [ProbeResult] {
        let (_, cached) = try await open { connection, capabilities in
            guard capabilities.contains(.probeRefresh) else {
                throw DaemonProtocolError.unsupportedOperation
            }
            try Task.checkCancellation()
            guard case .probes(let results) = try await request(.probe(ids), on: connection) else {
                throw DaemonProtocolError.unexpectedFrame
            }
            return results
        }
        return cached
    }

    @concurrent
    package func destinationList(forManagement: Bool = false) async throws -> DestinationList {
        let (_, list) = try await open { connection, capabilities in
            // The picker merges duplicate IDs. Settings must still let the user delete a
            // standalone import when a subscription also supplies that destination.
            guard
                case .nodes(let nodes) = try await request(
                    .listNodes(source: forManagement ? .manual : nil), on: connection),
                case .settings(let savedID) = try await request(.getSettings, on: connection)
            else {
                throw DaemonProtocolError.unexpectedFrame
            }
            var list = DestinationList(
                nodes: nodes, savedNodeID: savedID, capabilities: capabilities)
            // The picker opens with cached values for standalone and nested rows.
            // Keep these reads separate from the near-1 MiB catalog and visibility hints.
            if !forManagement && capabilities.contains(.probeCache) {
                for start in stride(from: 0, to: nodes.count, by: 256) {
                    try Task.checkCancellation()
                    let ids = nodes[start...].prefix(256).map(\.id)
                    guard
                        case .probes(let results) = try? await request(
                            .cachedProbes(ids), on: connection)
                    else { break }
                    for result in results { list.probes[result.nodeID] = result }
                }
            }
            let needsHosts = nodes.contains { node in
                guard let id = node.source?.id else { return false }
                return id != "local"
            }
            // The picker can work without host names. Settings needs every subscription,
            // even if all its nodes were deduplicated against another source.
            if capabilities.contains(.subscriptions) && (forManagement || needsHosts) {
                do {
                    guard
                        case .subscriptions(let subscriptions) = try await request(
                            .listSubscriptions, on: connection)
                    else { throw DaemonProtocolError.unexpectedFrame }
                    list.subscriptions = subscriptions
                } catch  where !forManagement && !Task.isCancelled {
                    return list
                }
            }
            return list
        }
        return list
    }

    @discardableResult
    @concurrent
    package func updatePortals(_ change: PortalChange) async throws -> PortalResult {
        // A provider fetch can take up to 20 seconds in the daemon.
        let (_, result) = try await open(timeout: .seconds(25)) { connection, capabilities in
            guard capabilities.contains(change.requiredCapability) else {
                throw DaemonProtocolError.unsupportedOperation
            }
            try Task.checkCancellation()
            let reply = try await request(.portal(change), on: connection)
            switch (change, reply) {
            case (.importNode, .nodesImported(let ids)): return PortalResult.nodesImported(ids)
            case (.addSubscription, .subscriptionAdded(let id)): return .subscriptionAdded(id)
            case (.refreshSubscription, .ok): return .subscriptionRefreshed
            case (.deleteNode(let id), .ok): return .nodeDeleted(id)
            case (.deleteSubscription(let id), .ok): return .subscriptionDeleted(id)
            default: throw DaemonProtocolError.unexpectedFrame
            }
        }
        return result
    }

    @concurrent
    package func submit(_ change: ConnectionChange) async throws {
        _ = try await open { connection, _ in
            try Task.checkCancellation()
            let reply = try await request(.change(change), on: connection)
            switch (change, reply) {
            case (.save, .ok), (.switchTo, .accepted), (.connect, .accepted),
                (.disconnect, .accepted):
                break
            default: throw DaemonProtocolError.unexpectedFrame
            }
        }
    }

    private func open<Value: Sendable>(
        timeout: Duration = .seconds(5),
        _ read:
            @escaping @Sendable (NetworkConnection<TCP>, Set<PortalCapability>) async throws ->
            Value
    ) async throws -> (NetworkConnection<TCP>, Value) {
        let (failures, signal) = AsyncStream<NWError>.makeStream(
            bufferingPolicy: .bufferingNewest(1))
        let connection = NetworkConnection(to: .unix(path: path)) { TCP() }
            .onStateUpdate { _, state in
                // Network.framework waits for a missing Unix socket to appear. Retry with a fresh
                // connection.
                if case .waiting(let error) = state { signal.yield(error) }
            }
        defer { signal.finish() }
        let result = try await withThrowingTaskGroup(of: Value.self) { group in
            group.addTask {
                guard
                    case .hello(let capabilities) = try await request(
                        .hello(clientVersion), on: connection)
                else {
                    throw DaemonProtocolError.unexpectedFrame
                }
                return try await read(connection, capabilities)
            }
            group.addTask {
                for await error in failures { throw error }
                throw CancellationError()
            }
            group.addTask {
                try await Task.sleep(for: timeout)
                throw DaemonProtocolError.handshakeTimeout
            }
            defer { group.cancelAll() }
            return try await group.next()!
        }
        return (connection, result)
    }

    private func subscribeAndReadStatus(
        _ connection: NetworkConnection<TCP>, _: Set<PortalCapability>
    )
        async throws
        -> ConnectionSnapshot
    {
        guard case .subscribed = try await request(.subscribe, on: connection),
            case .status(let snapshot) = try await request(.status, on: connection)
        else {
            throw DaemonProtocolError.unexpectedFrame
        }
        return snapshot
    }

    private func request(_ request: DaemonRequest, on connection: NetworkConnection<TCP>)
        async throws -> IncomingFrame.Reply
    {
        try await connection.send(request.frame())
        while true {
            let frame = try await readFrame(connection)
            if frame.kind == .event, request.id == DaemonRequest.status.id {
                // Events already delivered before the snapshot are superseded by that snapshot.
                _ = try frame.subscriptionEvent()
                continue
            }
            return try frame.reply(to: request)
        }
    }

    private func readFrame(_ connection: NetworkConnection<TCP>) async throws -> IncomingFrame {
        let prefix = try await connection.receive(exactly: 4).content
        let length = try DaemonProtocol.payloadLength(prefix)
        let body = try await connection.receive(exactly: length).content
        guard body.count == length else { throw DaemonProtocolError.invalidLength }
        return try JSONDecoder().decode(IncomingFrame.self, from: body)
    }
}
