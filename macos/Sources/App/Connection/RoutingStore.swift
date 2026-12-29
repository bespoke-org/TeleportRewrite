import DaemonClient
import Observation

@Observable
final class RoutingStore {
    private let client: DaemonClient?
    @ObservationIgnored private var revision = 0
    @ObservationIgnored var onSourceConflict: (() async -> Void)?
    var datapathWarnings = 0
    private(set) var snapshot: Routing?
    private(set) var saving = false
    var notice: String?

    init(client: DaemonClient?) {
        self.client = client
    }

    func load() async {
        guard let client, !Task.isCancelled else { return }
        revision += 1
        guard !saving else { return }
        let request = revision
        let result = try? await client.getRouting()
        guard !Task.isCancelled, request == revision else { return }
        snapshot = result
    }

    static let savedWarning =
        "Change saved. Teleport couldn’t confirm which rules are active. Reconnect to apply the saved rules."
    static let busyMessage = "Routing is busy. Try again shortly."

    enum Change {
        case source(RoutingSource?)
        case add(LocalRule)
        case remove([LocalRule])
    }

    @discardableResult
    func update(_ change: Change) async -> Bool {
        guard !saving, client != nil else { return false }
        notice = nil
        let result = await save(change)
        notice = result.notice
        return result.saved
    }

    // Return the result to the window that initiated the edit.
    func save(_ change: Change) async -> (saved: Bool, notice: String?) {
        guard !saving, let client else { return (false, Self.busyMessage) }
        revision += 1
        saving = true
        defer { saving = false }
        var warning: String?
        var failure: String?
        do {
            switch change {
            case .source(let source): try await client.setRoutingSource(source)
            case .add(let rule): try await client.addLocalRule(rule)
            case .remove(let rules): try await client.removeLocalRules(rules)
            }
        } catch let error as DaemonFailure where error.isRoutingNotApplied {
            // Treat the edit as saved so the add sheet closes before we show the warning.
            warning = Self.savedWarning
        } catch let error as DaemonFailure where error.isRoutingBusy {
            failure = Self.busyMessage
        } catch {
            // Never expose provider diagnostics.
            let code = (error as? DaemonFailure)?.code
            switch (change, code) {
            case (.add, .conflict): failure = "Local rule already exists."
            case (.add(let rule), .invalidRequest):
                switch rule.kind {
                case .geosite, .geoip:
                    failure =
                        (error as? DaemonFailure)?.missingLocalGroup == nil
                        ? "Check the group or the rule limit."
                        : "Unknown \(rule.kind.title) group."
                default: failure = "Check the target or the rule limit."
                }
            case (.source, .invalidRequest):
                failure =
                    "The installed Xray data is missing a GeoSite or GeoIP group. Your selection hasn’t changed."
            case (.source, .conflict), (.source, .notFound):
                failure = "The provider rules changed. Select the set again."
                await onSourceConflict?()
            case (.remove, .notFound), (.remove, .conflict):
                failure = "A selected rule changed. Nothing was removed. Check Rules."
            case (.add, _): failure = "Check Rules before retrying."
            default: failure = "Couldn’t confirm the change. Check Routing before trying again."
            }
        }
        // A lost reply can hide a successful change. Read back even on failure, repeating
        // only if another refresh was requested while the read was in flight.
        while true {
            let request = revision
            let result = try? await client.getRouting()
            if request == revision {
                snapshot = result
                return (failure == nil, warning ?? failure)
            }
        }
    }

    func check(_ domain: String, mode: RunMode) async throws -> RouteDecision {
        guard let client else { throw DaemonProtocolError.unsupportedOperation }
        return try await client.checkDomain(domain, mode: mode)
    }

    func rules(for source: RoutingSource) async throws -> [ProviderRule] {
        guard let client else { throw DaemonProtocolError.unsupportedOperation }
        return try await Self.collectRules { offset in
            try await client.listProviderRules(source: source, offset: offset)
        }
    }

    static func collectRules(page: (UInt32) async throws -> ProviderRules) async throws
        -> [ProviderRule]
    {
        var rows: [ProviderRule] = []
        var total: UInt32?
        while true {
            try Task.checkCancellation()
            let result = try await page(UInt32(rows.count))
            if let total, result.total != total { throw DaemonProtocolError.unexpectedFrame }
            total = result.total
            rows.append(contentsOf: result.rules)
            if rows.count == result.total { return rows }
            guard !result.rules.isEmpty, rows.count < result.total else {
                throw DaemonProtocolError.unexpectedFrame
            }
        }
    }
}
