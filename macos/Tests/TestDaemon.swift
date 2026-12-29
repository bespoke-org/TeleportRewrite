import Foundation
import Network
import Testing

@testable import DaemonClient

/// Each test owns one temporary Unix socket and controls the daemon's events and settings replies.
@MainActor
final class TestDaemon {
    private let path = "/tmp/tp-test-\(UUID().uuidString).sock"
    var client: DaemonClient { .init(path: path, clientVersion: "test") }
    private var events: AsyncStream<String>.Continuation?
    private var statusPayload = ""
    private(set) var statusReads = 0
    var eventBeforeStatus: String?
    private let settings = AsyncStream<String>.makeStream()
    private let acknowledgements = AsyncStream<Void>.makeStream()
    private var completion: AsyncStream<String>.Continuation?
    private var server: Task<Void, Never>?
    private(set) var commands: [String] = []
    var dropNextHello = false
    var cachedProbes: String?
    var probeEvents: [String]?
    var probeEventInterval: Duration = .zero
    var subscriptions: String?
    var routing: String?
    var providerRules: String?
    var domainCheck: String?
    private(set) var domainChecks = 0
    var routingCapabilities = [
        "get_routing", "set_routing_source", "list_provider_rules", "add_local_rule",
        "remove_local_rules", "check_domain",
    ]
    var errors: [String: String] = [:]
    var supportsDeletion = false
    var supportsRefresh = false
    var linkImport: String?
    var subscriptionImport: String?
    var legacyPortalImport: String?
    var supportsNodeImport = false
    var refreshWarning = false
    var supportsKillSwitch = false

    private var capabilities: String {
        var names: [String] = []
        if supportsKillSwitch { names.append(#""kill_switch""#) }
        if cachedProbes != nil || probeEvents != nil { names.append(#""probe_cache""#) }
        if probeEvents != nil { names.append(#""probe""#) }
        if subscriptions != nil { names.append(#""subscriptions""#) }
        if routing != nil { names += routingCapabilities.map { #""\#($0)""# } }
        if supportsRefresh { names.append(#""subscription_fetch""#) }
        if linkImport != nil { names.append(#""import_link_if_missing""#) }
        if subscriptionImport != nil { names.append(#""import_subscription_if_missing""#) }
        if supportsNodeImport { names.append(#""node_import""#) }
        if legacyPortalImport != nil { names.append(#""import_legacy_portal""#) }
        if supportsDeletion { names.append(#""portal_deletion""#) }
        return names.joined(separator: ",")
    }

    func listen(_ respond: @escaping @Sendable (NetworkConnection<TCP>) async throws -> Void)
        async throws
    {
        let (ready, signal) = AsyncThrowingStream<Void, Error>.makeStream()
        let listener = try NetworkListener(
            using: .parameters { TCP() }.localEndpoint(.unix(path: path))
        )
        .onStateUpdate { _, state in
            if case .ready = state { signal.finish() }
        }
        server = Task {
            do { try await listener.run(respond) } catch { signal.finish(throwing: error) }
        }
        for try await _ in ready {}
    }

    func start(snapshot: String, reject: Bool = false, holdAcknowledgement: Bool = false)
        async throws
    {
        setSnapshot(snapshot)
        try await listen { [weak self, settings, acknowledgements] connection in
            func reply(_ id: Int, outcome: String) async throws {
                try await connection.send(
                    wireFrame(#"{"kind":"response","id":\#(id),"outcome":\#(outcome)}"#))
            }
            func waitForAcknowledgement() async -> Bool {
                guard holdAcknowledgement else { return true }
                var iterator = acknowledgements.stream.makeAsyncIterator()
                return await iterator.next() != nil
            }
            while true {
                let (id, op) = try await readTestRequest(connection)
                if let error = await self?.errors[op] {
                    await self?.record(op)
                    try await reply(id, outcome: #"{"status":"error","error":\#(error)}"#)
                    return
                }
                let payload: String
                switch op {
                case "hello":
                    if await self?.shouldDropHello() == true { return }
                    let capabilities = await self?.capabilities ?? ""
                    payload =
                        #"{"result":"hello","protocol_version":19,"capabilities":[\#(capabilities)]}"#
                case "cached_probes":
                    payload = #"{"result":"probes","results":\#(await self?.cachedProbes ?? "[]")}"#
                case "probe_nodes":
                    await self?.record(op)
                    try await reply(
                        id, outcome: #"{"status":"ok","response":{"result":"accepted"}}"#)
                    guard await waitForAcknowledgement() else { return }
                    let interval = await self?.probeEventInterval ?? .zero
                    for result in await self?.probeEvents ?? [] {
                        if interval > .zero { try await Task.sleep(for: interval) }
                        try await reply(
                            id,
                            outcome:
                                #"{"status":"ok","response":{"result":"probe","sample":\#(result)}}"#
                        )
                    }
                    payload = #"{"result":"ok"}"#
                case "subscribe": payload = #"{"result":"subscribed","topics":["state","notice"]}"#
                case "status":
                    guard let (status, stream) = await self?.beginObservation() else { return }
                    var sequence = 0
                    if let event = await self?.eventBeforeStatus {
                        sequence += 1
                        try await connection.send(
                            wireFrame(#"{"kind":"event","seq":\#(sequence),"event":\#(event)}"#))
                    }
                    try await reply(id, outcome: #"{"status":"ok","response":\#(status)}"#)
                    for await event in stream {
                        sequence += 1
                        try await connection.send(
                            wireFrame(#"{"kind":"event","seq":\#(sequence),"event":\#(event)}"#))
                    }
                    return
                case "list_nodes":
                    payload =
                        #"""
                        {"result":"nodes","nodes":[{"id":"oslo",\#
                        "name":"Oslo"},{"id":"warsaw","name":"Warsaw"}]}
                        """#
                case "get_settings":
                    var iterator = settings.stream.makeAsyncIterator()
                    if let outcome = await iterator.next() { try await reply(id, outcome: outcome) }
                    continue
                case "import_link_if_missing":
                    await self?.record(op)
                    payload = try #require(await self?.linkImport)
                case "import_subscription_if_missing":
                    await self?.record(op)
                    payload = try #require(await self?.subscriptionImport)
                case "import_legacy_portal":
                    await self?.record(op)
                    payload = try #require(await self?.legacyPortalImport)
                case "refresh_subscription":
                    await self?.record(op)
                    if reject {
                        try await reply(
                            id,
                            outcome:
                                #"{"status":"error","error":{"code":"io","message":"private"}}"#)
                        return
                    }
                    payload =
                        await self?.refreshWarning == true
                        ? #"{"result":"ok","warning":"private"}"# : #"{"result":"ok"}"#
                case "list_subscriptions":
                    payload =
                        #"{"result":"subscriptions","subscriptions":\#(await self?.subscriptions ?? "[]")}"#
                case "get_routing": payload = try #require(await self?.routing)
                case "list_provider_rules": payload = try #require(await self?.providerRules)
                case "check_domain":
                    payload = try #require(await self?.domainReply())
                    guard await waitForAcknowledgement() else { return }
                case "patch_settings", "set_routing_source", "add_local_rule", "remove_local_rules":
                    await self?.record(op)
                    if reject && op == "set_routing_source" {
                        try await reply(
                            id,
                            outcome:
                                #"{"status":"error","error":{"code":"invalid_request","message":"private"}}"#
                        )
                        return
                    }
                    guard await waitForAcknowledgement() else { return }
                    payload = #"{"result":"ok"}"#
                case "disconnect", "connect", "switch_node":
                    guard let outcomes = await self?.beginChange(op) else { return }
                    if reject {
                        try await reply(
                            id,
                            outcome:
                                #"""
                                {"status":"error","error":{"code":"conflict",\#
                                "message":"session_gate is busy"}}
                                """#
                        )
                        return
                    }
                    guard await waitForAcknowledgement() else { return }
                    try await reply(
                        id, outcome: #"{"status":"ok","response":{"result":"accepted"}}"#)
                    for await outcome in outcomes {
                        try await reply(id, outcome: outcome)
                        return
                    }
                    return
                default:
                    Issue.record("Unexpected request: \(op)")
                    return
                }
                try await reply(id, outcome: #"{"status":"ok","response":\#(payload)}"#)
                switch op {
                case "hello", "subscribe", "list_nodes", "cached_probes": continue
                default: return
                }
            }
        }
    }

    private func domainReply() -> String? {
        domainChecks += 1
        return domainCheck
    }

    private func beginChange(_ op: String) -> AsyncStream<String> {
        completion?.finish()
        let (stream, continuation) = AsyncStream<String>.makeStream()
        completion = continuation
        record(op)
        return stream
    }

    func finishChange(_ outcome: String) {
        completion?.yield(outcome)
        completion?.finish()
        completion = nil
    }

    private func shouldDropHello() -> Bool {
        defer { dropNextHello = false }
        return dropNextHello
    }

    private func beginObservation() -> (String, AsyncStream<String>) {
        events?.finish()
        let (stream, continuation) = AsyncStream<String>.makeStream()
        events = continuation
        statusReads += 1
        return (statusPayload, stream)
    }

    // Update the authoritative snapshot without delivering an event to the current subscriber.
    func setSnapshot(_ snapshot: String) {
        statusPayload = #"{"result":"status",\#(snapshot)}"#
    }

    func emit(_ event: String, completesChange: Bool = true) {
        if let frame = try? JSONSerialization.jsonObject(with: Data(event.utf8)) as? [String: Any],
            var view = frame["view"] as? [String: Any]
        {
            view["result"] = "status"
            do {
                statusPayload = String(
                    decoding: try JSONSerialization.data(withJSONObject: view), as: UTF8.self)
                if completesChange, let stage = view["stage"] as? String,
                    ["connected", "disconnected", "reconnecting", "waiting_for_network"].contains(
                        stage)
                {
                    finishChange(#"{"status":"ok","response":\#(statusPayload)}"#)
                }
            } catch {
                Issue.record(error)
            }
        }
        events?.yield(event)
    }
    func acknowledge() { acknowledgements.continuation.yield(()) }
    func dropAcknowledgement() { acknowledgements.continuation.finish() }
    func dropObservation() { events?.finish() }
    func replyToSettings(_ outcome: String) { settings.continuation.yield(outcome) }
    func savedDestination(_ id: String) {
        replyToSettings(
            #"{"status":"ok","response":{"result":"settings","selected_node":"\#(id)"}}"#)
    }

    private func record(_ command: String) { commands.append(command) }

    isolated deinit {
        completion?.finish()
        events?.finish()
        settings.continuation.finish()
        acknowledgements.continuation.finish()
        server?.cancel()
        try? FileManager.default.removeItem(atPath: path)
    }
}

func readTestRequest(_ connection: NetworkConnection<TCP>) async throws -> (Int, String) {
    let prefix = try await connection.receive(exactly: 4).content
    let length = try DaemonProtocol.payloadLength(prefix)
    let data = try await connection.receive(exactly: length).content
    let frame = try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
    let id = try #require(frame["id"] as? Int)
    let operation = try #require((frame["request"] as? [String: Any])?["op"] as? String)
    return (id, operation)
}

func wireFrame(_ json: String) -> Data {
    let data = Data(json.utf8)
    var prefix = UInt32(data.count).bigEndian
    return withUnsafeBytes(of: &prefix) { Data($0) } + data
}

@MainActor
func waitUntil(
    _ condition: () async -> Bool, sourceLocation: SourceLocation = #_sourceLocation
) async throws {
    let clock = ContinuousClock()
    let deadline = clock.now + .seconds(8)
    while await condition() == false {
        try #require(
            clock.now < deadline, "Timed out waiting for recovery",
            sourceLocation: sourceLocation)
        try await Task.sleep(for: .milliseconds(10))
    }
}
