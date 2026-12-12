import DaemonClient

enum DestinationCatalog: Equatable {
    case loading(DestinationList?)
    case unavailable
    case failed(DestinationList?)
    case loaded(DestinationList)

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

    func selectedID(for status: DaemonStatus, pendingChange: ConnectionChange? = nil) -> String? {
        guard case .reported(let snapshot) = status else { return nil }
        guard snapshot.stage == .disconnected else { return snapshot.nodeID }
        // A switch goes through Disconnected between stopping the old node and starting the chosen
        // one.
        if case .switchTo(let target) = pendingChange { return target }
        return savedNodeID
    }

    func change(to nodeID: String, status: DaemonStatus) -> ConnectionChange? {
        guard nodes.contains(where: { $0.id == nodeID }), nodeID != selectedID(for: status) else {
            return nil
        }
        switch status.stage {
        case .disconnected: return .save(nodeID)
        case .connected where status.isVPNConnected: return .switchTo(nodeID)
        default: return nil
        }
    }
}
