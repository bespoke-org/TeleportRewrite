import DaemonClient
import Foundation
import Observation

/// The panel keeps the previous names while it waits for a current snapshot and catalog.
@Observable
final class DestinationStore {
    private(set) var catalog = DestinationCatalog.loading(nil)
    private(set) var checking: [String: UUID] = [:]
    var notice: String?
    private let client: DaemonClient?
    @ObservationIgnored private var request: Task<Void, Never>?
    @ObservationIgnored private var probesDuringRefresh: [String: ProbeResult] = [:]
    @ObservationIgnored private var isOpen = false
    @ObservationIgnored var onInitialLoad: (() -> Void)?

    init(client: DaemonClient?) {
        self.client = client
    }

    func open(status: DaemonStatus) {
        isOpen = true
        catalog = status == .unavailable ? .unavailable : .loading(catalog.list)
    }

    func close() {
        isOpen = false
        guard onInitialLoad == nil else { return }
        request?.cancel()
        request = nil
        if catalog != .unavailable { catalog = .loading(catalog.list) }
    }

    func receive(_ status: DaemonStatus, previous: DaemonStatus, change: ConnectionChange?) {
        guard status.isAvailable else {
            request?.cancel()
            request = nil
            catalog = status == .checking ? .loading(nil) : .unavailable
            return
        }
        // Reopening during a save must not replace the acknowledgement with older settings.
        if case .save = change { return }
        if !previous.isAvailable
            || (status.stage == .disconnected && previous.stage != .disconnected)
        {
            refresh()
        } else if case .loading = catalog, request == nil {
            refresh()
        }
    }

    func refresh() {
        guard isOpen || onInitialLoad != nil, let client else { return }
        request?.cancel()
        probesDuringRefresh.removeAll()
        catalog = .loading(catalog.list)
        request = Task { [weak self] in
            let result = try? await client.destinationList()
            guard !Task.isCancelled, let self else { return }
            if var list = result {
                // Cache reads may predate a manual result delivered during this refresh.
                for node in list.nodes where probesDuringRefresh[node.id] != nil {
                    list.probes[node.id] = probesDuringRefresh[node.id]
                }
                catalog = .loaded(list)
            } else {
                catalog = .failed(catalog.list)
            }
            probesDuringRefresh.removeAll()
            request = nil
            let completion = onInitialLoad
            onInitialLoad = nil
            completion?()
        }
    }

    func checkLatency(_ nodes: [Destination]) {
        guard let client, case .loaded(let list) = catalog, list.capabilities.contains(.probe)
        else { return }
        let batch = UUID()
        var ids: [String] = []
        for node in nodes where checking[node.id] == nil {
            checking[node.id] = batch
            ids.append(node.id)
        }
        guard !ids.isEmpty else { return }
        notice = nil
        Task { [weak self] in
            do {
                try await client.probe(ids) { [weak self] result in
                    await self?.measured(result)
                }
            } catch {
                // A completed row may already be part of a newer check.
                guard let self else { return }
                checking = checking.filter { $0.value != batch }
                notice =
                    error as? DaemonProtocolError == .timeout
                    ? "Timed out waiting for latency results. Checks may still be running."
                    : "Couldn’t finish checking latency. Try again."
            }
        }
    }

    private func measured(_ result: ProbeResult) {
        checking[result.nodeID] = nil
        guard result.isMeasurement else {
            notice = "Couldn’t check latency for some servers. Try again."
            return
        }
        if request != nil {
            probesDuringRefresh[result.nodeID] = result
            return
        }
        guard case .loaded(var list) = catalog,
            list.nodes.contains(where: { $0.id == result.nodeID })
        else { return }
        list.probes[result.nodeID] = result
        catalog = .loaded(list)
    }

    func saved(_ target: String) {
        guard var list = catalog.list else { return }
        list.savedNodeID = target
        catalog = .loaded(list)
    }

    isolated deinit { request?.cancel() }
}

enum DestinationCatalog: Equatable {
    case loading(DestinationList?)
    case unavailable
    case failed(DestinationList?)
    case loaded(DestinationList)

    var canAddFirstPortal: Bool {
        guard case .loaded(let list) = self, list.nodes.isEmpty else { return false }
        return list.capabilities.contains(.nodeImport)
            || list.capabilities.isSuperset(of: [.subscriptions, .subscriptionFetch])
    }

    var list: DestinationList? {
        switch self {
        case .loaded(let list), .loading(let list?), .failed(let list?): list
        default: nil
        }
    }
}

extension DestinationList {
    var validSavedNodeID: String? {
        guard let savedNodeID, nodes.contains(where: { $0.id == savedNodeID }) else { return nil }
        return savedNodeID
    }

    func selectedID(for status: DaemonStatus) -> String? {
        guard case .reported(let snapshot) = status else { return nil }
        return snapshot.stage == .disconnected ? savedNodeID : snapshot.nodeID
    }

    func change(to nodeID: String, status: DaemonStatus) -> ConnectionChange? {
        guard nodes.contains(where: { $0.id == nodeID }), nodeID != selectedID(for: status) else {
            return nil
        }
        if status.isVPNConnected || status.isRecoveringVPN { return .switchTo(nodeID) }
        return status.stage == .disconnected ? .save(nodeID) : nil
    }
}
