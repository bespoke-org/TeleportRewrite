import DaemonClient

enum ConnectionMessage: Equatable {
    case text(String)
    case backgroundApproval
    case setUpHelper
    case retryHelperSetup
    case retryAgentSetup
    case helperUnavailable
    case updateHelper
    case cancellationUnconfirmed

    var text: String {
        switch self {
        case .text(let message): message
        case .backgroundApproval:
            """
            In System Settings › General › Login Items & Extensions, \
            turn on Teleport under Background App Activity.
            """
        case .setUpHelper:
            "Set Up Connection…"
        case .retryHelperSetup:
            "Network helper setup failed. Try again."
        case .retryAgentSetup:
            "Retry background service setup"
        case .helperUnavailable:
            "Teleport couldn’t use its network helper. Try connecting again."
        case .updateHelper:
            "Restart your Mac to finish updating the network helper, then open Teleport and connect again."
        case .cancellationUnconfirmed:
            "Couldn’t confirm cancellation. Check your connection."
        }
    }

    static func unconfirmed(_ change: ConnectionChange) -> Self {
        switch change {
        case .disconnect: .text("Your connection may still be on.")
        case .save: .text("Couldn’t tell whether the destination was saved.")
        case .connect, .switchTo: .text("Couldn’t check your connection.")
        }
    }

    static func failure(
        for change: ConnectionChange?, _ failure: DaemonFailure?, managedHelper: Bool
    ) -> ConnectionMessage {
        if change != .disconnect, managedHelper, let failure {
            if failure.isHelperVersionMismatch { return .updateHelper }
            if failure.code == .permissionDenied || failure.code == .helperUnavailable {
                return .helperUnavailable
            }
        }
        if failure?.isProtectionFailure == true {
            return .text(
                "Teleport couldn’t verify the kill switch. Check your firewall settings or choose another portal."
            )
        }
        if failure?.isRouteConflict == true {
            switch change {
            case .connect, .switchTo, nil:
                return .text(
                    """
                    A network route Teleport needs is already in use. \
                    If another VPN is connected, disconnect it and try again.
                    """
                )
            case .disconnect, .save: break
            }
        }
        if let group = failure?.missingLocalGroup {
            return .text("\(group) is unavailable. Remove this local rule in Settings → Routing.")
        }
        if failure?.missingProviderGroup == true {
            return .text(
                "A provider group is unavailable. Change or turn off provider rules in Settings → Routing."
            )
        }
        if failure?.isRouteUnavailable == true {
            return .text(
                "Teleport couldn’t find a network route. Check your connection and try again.")
        }
        if failure?.code == .notFound, change != .disconnect {
            return .text("That destination is unavailable. Choose another.")
        }
        if failure?.isXrayUnavailable == true {
            switch change {
            case .connect, .switchTo, nil:
                return managedHelper
                    ? .text(
                        "Teleport couldn’t run its copy of Xray. Reinstall Teleport and try again.")
                    : .text("The daemon couldn’t run Xray. Check its Xray installation and path.")
            case .disconnect, .save: break
            }
        }
        switch change {
        case .connect: return .text("Couldn’t connect. Try again or choose another destination.")
        case .disconnect: return .unconfirmed(.disconnect)
        case .switchTo: return .text("Couldn’t switch destinations.")
        case .save: return .text("Couldn’t save the destination. Try choosing it again.")
        case nil: return .text("Try connecting again or choose another destination.")
        }
    }
}

extension ConnectionModel {
    var connectionMessage: ConnectionMessage? {
        if awaitingBackgroundApproval { return .backgroundApproval }
        if case .failed = services.agentState, services.canRetryRegistration {
            return .retryAgentSetup
        }
        if lastMessage == .helperUnavailable || (canRecoverAgent && lastMessage == nil) {
            switch services.helperState {
            case .requiresApproval: return .backgroundApproval
            case .failed: return .retryHelperSetup
            case nil where services.hasInspectedHelper: return .setUpHelper
            default: break
            }
        }
        return lastMessage
    }

    var statusTitle: String {
        if protectionUnconfirmed { return "Kill switch unconfirmed" }
        if blocking { return "Internet blocked" }
        if awaitingBackgroundApproval { return "Permission needed" }
        if case .failed = services.agentState {
            return services.canRetryRegistration
                ? "Setup incomplete" : "Couldn’t open the connection"
        }
        if services.isRestartingAgent { return "Resetting the connection…" }
        if canRecoverAgent { return "Service unavailable" }
        guard let stage = status.stage else { return "Checking connection…" }
        if stage == .disconnecting, !canCancelConnection { return "Disconnecting…" }
        switch pendingChange {
        case .disconnect: return "Disconnecting…"
        case .connect where stage != .waitingForNetwork: return "Connecting…"
        case .switchTo where stage != .waitingForNetwork: return "Switching…"
        default: break
        }
        switch stage {
        case .disconnected: return "Disconnected"
        case .connecting: return "Connecting…"
        case .reconnecting: return "Reconnecting…"
        case .waitingForNetwork: return "Waiting for network…"
        case .disconnecting: return "Disconnecting…"
        case .connected:
            if status.isVPNConnected { return "Connected" }
            return status.snapshot?.mode == .proxy ? "Proxy only" : "Unknown connection mode"
        }
    }
}
