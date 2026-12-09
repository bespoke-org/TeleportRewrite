import Foundation

package enum ConnectionStage: String, Decodable, Sendable {
    case disconnected, connecting, connected, disconnecting
}

package struct ConnectionSnapshot: Equatable, Decodable, Sendable {
    package let stage: ConnectionStage
    package let nodeID: String?
    package let lastError: String?

    private enum CodingKeys: String, CodingKey {
        case stage
        case nodeID = "node_id"
        case lastError = "last_error"
    }

    private struct ReportedError: Decodable {
        let message: String
    }

    package init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        stage = try values.decode(ConnectionStage.self, forKey: .stage)
        nodeID = try values.decodeIfPresent(String.self, forKey: .nodeID)
        lastError = try values.decodeIfPresent(ReportedError.self, forKey: .lastError)?.message
    }
}

package enum DaemonStatus: Equatable, Sendable {
    case checking
    case unavailable
    case reported(ConnectionSnapshot)

    package var isAvailable: Bool {
        if case .reported = self { return true }
        return false
    }

    package var connectedNodeID: String? {
        guard case .reported(let snapshot) = self, snapshot.stage == .connected else { return nil }
        return snapshot.nodeID
    }

    package var isConnected: Bool {
        if case .reported(let snapshot) = self { return snapshot.stage == .connected }
        return false
    }
}

package struct Destination: Identifiable, Equatable, Decodable, Sendable {
    package let id: String
    package let name: String
}
