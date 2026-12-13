import DaemonClient

/// A command belongs to the menu. Its phase is independent of the daemon's connection stage.
enum ConnectionCommand {
    case idle
    case preparingHelper(String)
    case submitting(ConnectionChange)
    case confirming(ConnectionChange)
    // These phases wait for a fresh snapshot before deciding what happened.
    case timedOut(ConnectionChange)
    case lostReply(ConnectionChange)
    case failedCancel(ConnectionChange, during: ConnectionStage?)

    var change: ConnectionChange? {
        switch self {
        case .idle: nil
        case .preparingHelper(let target): .connect(target)
        case .submitting(let change), .confirming(let change), .timedOut(let change),
            .lostReply(let change):
            change
        case .failedCancel: .disconnect
        }
    }

    var isPreparingHelper: Bool {
        if case .preparingHelper = self { return true }
        return false
    }
}

extension ConnectionChange {
    func canCancel(in status: DaemonStatus) -> Bool {
        // A startup observed before its acknowledgement is already running in the daemon.
        guard self != .disconnect else { return false }
        if status.stage == .connecting || status.isRecoveringVPN { return true }
        // Only teardown of the old node has a replacement left to cancel.
        if case .switchTo(let target) = self, status.stage == .disconnecting {
            return status.snapshot?.nodeID != target
        }
        return false
    }

    func startsNewInterval(from previous: ConnectionStage?, to stage: ConnectionStage) -> Bool {
        // Failure cleanup and startup of a replacement each get their own deadline.
        if previous == .connecting, stage == .disconnecting { return true }
        if case .switchTo = self, previous == .disconnecting {
            return stage == .disconnected || stage == .connecting
        }
        return false
    }

    func isConfirmed(by status: DaemonStatus) -> Bool {
        switch self {
        case .connect(let id): status.connectedVPNNodeID == id
        // During recovery only the selection is confirmed. The VPN remains unavailable.
        case .switchTo(let id):
            status.connectedVPNNodeID == id
                || (status.isRecoveringVPN && status.snapshot?.nodeID == id)
        case .disconnect: status.stage == .disconnected
        case .save: false  // Confirmed by the settings reply.
        }
    }
}
