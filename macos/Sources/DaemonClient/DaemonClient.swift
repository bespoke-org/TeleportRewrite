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
        _ publish: @Sendable (DaemonStatus) async -> Void,
        onDatapathWarning: @Sendable () async -> Void = {}
    ) async {
        let initialDelay = Duration.milliseconds(250)
        var retryDelay = initialDelay
        subscribe: while !Task.isCancelled {
            do {
                let (connection, (snapshot, warned)) = try await open(subscribeAndReadStatus)
                retryDelay = initialDelay
                await publish(.reported(snapshot))
                if warned { await onDatapathWarning() }
                var latest = snapshot
                while !Task.isCancelled {
                    let frame = try await readFrame(connection)
                    switch try frame.subscriptionEvent() {
                    case .errorNotice:
                        // Notices have no request ID. Refresh the snapshot in case the
                        // final state was missed, leaving any pending command alone.
                        continue subscribe
                    case .datapathWarning: await onDatapathWarning()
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
            // Keep these reads separate from the near-1 MiB catalog.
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

    @concurrent
    package func probe(
        _ ids: [String], idleTimeout: Duration = .seconds(120),
        publish: @escaping @Sendable (ProbeResult) async -> Void
    ) async throws {
        guard !ids.isEmpty else { return }
        let command = DaemonRequest.probeNodes(ids)
        let (connection, _) = try await open { connection, capabilities in
            guard capabilities.contains(.probe) else {
                throw DaemonProtocolError.unsupportedOperation
            }
            guard case .accepted = try await request(command, on: connection)
            else { throw DaemonProtocolError.unexpectedFrame }
        }

        var pending = Set(ids)
        while true {
            try Task.checkCancellation()
            let reply = try await withTimeout(idleTimeout) {
                try await readFrame(connection).reply(to: command)
            }
            switch reply {
            case .probe(let result) where pending.remove(result.nodeID) != nil:
                await publish(result)
            case .ok where pending.isEmpty: return
            default: throw DaemonProtocolError.unexpectedFrame
            }
        }
    }

    @concurrent
    package func shareLink(_ target: PortalTarget) async throws -> String {
        let reply = try await perform(.shareLink(target), requiring: .portalSharing)
        guard case .shareLink(let link) = reply, !link.isEmpty else {
            throw DaemonProtocolError.unexpectedFrame
        }
        return link
    }

    /// Returns whether any profiles were skipped, including on a retry after a lost reply.
    @concurrent
    package func importLinkIfMissing(_ link: String, kind: PortalTarget.Kind) async throws -> Bool {
        let reply = try await perform(
            .importLinkIfMissing(link, kind: kind), requiring: .importLinkIfMissing,
            timeout: .seconds(25))
        switch (kind, reply) {
        case (.portal, .nodesImported(let ids, let warning)) where ids.count <= 1:
            return warning
        case (.subscription, .subscriptionAdded(_, let warning)),
            (.subscription, .subscriptionAlreadyPresent(let warning)):
            return warning
        default: throw DaemonProtocolError.unexpectedFrame
        }
    }

    @concurrent
    package func importSubscriptionIfMissing(_ url: String) async throws
        -> (id: String?, hasWarning: Bool)
    {
        let reply = try await perform(
            .importSubscriptionIfMissing(url), requiring: .importSubscriptionIfMissing,
            timeout: .seconds(25))
        switch reply {
        case .subscriptionAdded(let id, let hasWarning): return (id, hasWarning)
        case .subscriptionAlreadyPresent(let warning): return (nil, warning)
        default: throw DaemonProtocolError.unexpectedFrame
        }
    }

    @concurrent
    package func importLegacyPortal(_ link: String) async throws -> (
        ids: [String], hasWarning: Bool
    ) {
        let reply = try await perform(
            .importLegacyPortal(link), requiring: .importLegacyPortal, timeout: .seconds(25))
        guard case .nodesImported(let ids, let hasWarning) = reply else {
            throw DaemonProtocolError.unexpectedFrame
        }
        return (ids, hasWarning)
    }

    @discardableResult
    @concurrent
    package func updatePortals(_ change: PortalChange) async throws -> PortalResult {
        // A refresh can spend 20 seconds fetching and another 5 replacing active rules.
        let timeout: Duration =
            if case .refreshSubscription = change { .seconds(30) } else { .seconds(25) }
        let reply = try await perform(
            .portal(change), requiring: change.requiredCapability, timeout: timeout)
        switch (change, reply) {
        case (.importNode, .nodesImported(let ids, _)): return .nodesImported(ids)
        case (.addSubscription, .subscriptionAdded(let id, _)): return .subscriptionAdded(id)
        case (.refreshSubscription, .ok(let hasWarning)):
            return .subscriptionRefreshed(hasWarning: hasWarning)
        case (.deleteNode(let id), .ok): return .nodeDeleted(id)
        case (.deleteSubscription(let id), .ok): return .subscriptionDeleted(id)
        default: throw DaemonProtocolError.unexpectedFrame
        }
    }

    @concurrent
    package func getRouting() async throws -> Routing {
        let (_, routing) = try await open { connection, capabilities in
            guard capabilities.contains(.getRouting) else {
                throw DaemonProtocolError.unsupportedOperation
            }
            guard case .routing(var routing) = try await request(.getRouting, on: connection)
            else { throw DaemonProtocolError.unexpectedFrame }
            routing.capabilities = capabilities
            return routing
        }
        return routing
    }

    @concurrent
    package func setRoutingSource(_ source: RoutingSource?) async throws {
        try await apply(.setRoutingSource(source), requiring: .setRoutingSource)
    }

    @concurrent
    package func listProviderRules(source: RoutingSource, offset: UInt32 = 0) async throws
        -> ProviderRules
    {
        let reply = try await perform(
            .listProviderRules(source: source, offset: offset), requiring: .listProviderRules)
        guard case .providerRules(let page) = reply else {
            throw DaemonProtocolError.unexpectedFrame
        }
        return page
    }

    @concurrent
    package func addLocalRule(_ rule: LocalRule) async throws {
        try await apply(.addLocalRule(rule), requiring: .addLocalRule)
    }

    @concurrent
    package func removeLocalRules(_ rules: [LocalRule]) async throws {
        try await apply(.removeLocalRules(rules), requiring: .removeLocalRules)
    }

    @concurrent
    package func checkDomain(_ domain: String, mode: RunMode) async throws -> RouteDecision {
        guard mode != .unknown else { throw DaemonProtocolError.unsupportedOperation }
        let reply = try await perform(.checkDomain(domain, mode: mode), requiring: .checkDomain)
        guard case .domainCheck(let decision) = reply else {
            throw DaemonProtocolError.unexpectedFrame
        }
        return decision
    }

    @concurrent
    package func setKillSwitch(_ enabled: Bool) async throws {
        try await apply(.killSwitch(enabled), requiring: .killSwitch)
    }

    private func apply(_ command: DaemonRequest, requiring capability: PortalCapability)
        async throws
    {
        // Wait past Xray’s 5-second deadline for a saved-but-not-applied reply.
        let timeout: Duration =
            switch capability {
            case .setRoutingSource, .addLocalRule, .removeLocalRules: .seconds(10)
            default: .seconds(5)
            }
        guard case .ok = try await perform(command, requiring: capability, timeout: timeout) else {
            throw DaemonProtocolError.unexpectedFrame
        }
    }

    private func perform(
        _ command: DaemonRequest, requiring capability: PortalCapability,
        timeout: Duration = .seconds(5)
    ) async throws -> IncomingFrame.Reply {
        let (_, reply) = try await open(timeout: timeout) { connection, capabilities in
            guard capabilities.contains(capability) else {
                throw DaemonProtocolError.unsupportedOperation
            }
            try Task.checkCancellation()
            return try await request(command, on: connection)
        }
        return reply
    }

    @discardableResult
    @concurrent
    package func submit(_ change: ConnectionChange, timeout: Duration = .seconds(30)) async throws
        -> ConnectionSnapshot?
    {
        let command = DaemonRequest.change(change)
        let (connection, _) = try await open { connection, _ in
            try Task.checkCancellation()
            let reply = try await request(command, on: connection)
            switch (change, reply) {
            case (.save, .ok), (.switchTo, .accepted), (.connect, .accepted),
                (.disconnect, .accepted):
                break
            default: throw DaemonProtocolError.unexpectedFrame
            }
        }
        if case .save = change { return nil }
        return try await withTimeout(timeout) {
            guard case .status(let snapshot) = try await readFrame(connection).reply(to: command)
            else { throw DaemonProtocolError.unexpectedFrame }
            return snapshot
        }
    }

    // A subscription snapshot can be stale. Require a live reply from this installation.
    @concurrent
    package func updateStatus(daemon: URL, requireHelper: Bool = false) async throws
        -> ConnectionSnapshot
    {
        let (_, reply) = try await open(expectedDaemon: daemon, requireHelper: requireHelper) {
            connection, _ in
            try await request(.status, on: connection)
        }
        guard case .status(let status) = reply else { throw DaemonProtocolError.unexpectedFrame }
        return status
    }

    private func open<Value: Sendable>(
        timeout: Duration = .seconds(5),
        expectedDaemon: URL? = nil,
        requireHelper: Bool = false,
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
        let result = try await withTimeout(timeout, failures: failures) {
            guard
                case .hello(let capabilities, let version, let pid, let helperReady) =
                    try await request(
                        .hello(clientVersion, diagnostics: requireHelper), on: connection)
            else {
                throw DaemonProtocolError.unexpectedFrame
            }
            if let expectedDaemon {
                var path = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
                guard !requireHelper || helperReady == true, version == clientVersion, let pid,
                    pid > 0,
                    proc_pidpath(pid, &path, UInt32(path.count)) > 0,
                    URL(
                        fileURLWithFileSystemRepresentation: path, isDirectory: false,
                        relativeTo: nil)
                        == expectedDaemon.resolvingSymlinksInPath()
                else { throw DaemonProtocolError.unexpectedFrame }
            }
            return try await read(connection, capabilities)
        }
        return (connection, result)
    }

    private func withTimeout<Value: Sendable>(
        _ timeout: Duration, failures: AsyncStream<NWError>? = nil,
        operation: @escaping @Sendable () async throws -> Value
    ) async throws -> Value {
        try await withThrowingTaskGroup(of: Value.self) { group in
            group.addTask(operation: operation)
            if let failures {
                group.addTask {
                    for await error in failures { throw error }
                    throw CancellationError()
                }
            }
            group.addTask {
                try await Task.sleep(for: timeout)
                throw DaemonProtocolError.timeout
            }
            defer { group.cancelAll() }
            return try await group.next()!
        }
    }

    private func subscribeAndReadStatus(
        _ connection: NetworkConnection<TCP>, _: Set<PortalCapability>
    ) async throws -> (ConnectionSnapshot, Bool) {
        guard case .subscribed = try await request(.subscribe, on: connection) else {
            throw DaemonProtocolError.unexpectedFrame
        }
        try await connection.send(DaemonRequest.status.frame())
        var warned = false
        while true {
            let frame = try await readFrame(connection)
            if frame.kind == .event {
                // Status supersedes queued state events, but doesn't include routing warnings.
                if case .datapathWarning = try frame.subscriptionEvent() { warned = true }
                continue
            }
            guard case .status(let snapshot) = try frame.reply(to: .status) else {
                throw DaemonProtocolError.unexpectedFrame
            }
            return (snapshot, warned)
        }
    }

    private func request(_ request: DaemonRequest, on connection: NetworkConnection<TCP>)
        async throws -> IncomingFrame.Reply
    {
        try await connection.send(request.frame())
        return try await readFrame(connection).reply(to: request)
    }

    private func readFrame(_ connection: NetworkConnection<TCP>) async throws -> IncomingFrame {
        let prefix = try await connection.receive(exactly: 4).content
        let length = try DaemonProtocol.payloadLength(prefix)
        let body = try await connection.receive(exactly: length).content
        guard body.count == length else { throw DaemonProtocolError.invalidLength }
        return try JSONDecoder().decode(IncomingFrame.self, from: body)
    }
}
