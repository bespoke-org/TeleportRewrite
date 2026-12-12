import DaemonClient

enum ConnectionMessage: Equatable {
    enum Destination { case loginItems, teleportSettings }

    case text(String)
    case backgroundApproval
    case setUpHelper
    case retryHelperSetup
    case retryAgentSetup
    case helperUnavailable
    case updateHelper

    var text: String {
        switch self {
        case .text(let message): message
        case .backgroundApproval:
            """
            In System Settings › General › Login Items & Extensions, \
            turn on Teleport under Background App Activity.
            """
        case .setUpHelper:
            "Open Teleport Settings and click Set Up Connection… under Permissions."
        case .retryHelperSetup:
            "Open Teleport Settings and click Try Again under Permissions."
        case .retryAgentSetup:
            "Open Teleport Settings and click Try Again under Connection."
        case .helperUnavailable:
            "Teleport couldn’t use its network helper. Try connecting again."
        case .updateHelper:
            "Restart your Mac to finish the update. View details…"
        }
    }

    var destination: Destination? {
        switch self {
        case .backgroundApproval: .loginItems
        case .setUpHelper, .retryHelperSetup, .retryAgentSetup, .updateHelper: .teleportSettings
        case .text, .helperUnavailable: nil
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
        if failure?.code == .notFound, change != .disconnect {
            return .text("That destination is unavailable. Choose another.")
        }
        // TODO: Have the daemon identify Xray lookup failures so the menu can say it couldn't find
        // Xray and show where it looked.
        switch change {
        case .connect: return .text("Couldn’t connect. Try again or choose another destination.")
        case .disconnect: return .unconfirmed(.disconnect)
        case .switchTo: return .text("Couldn’t switch destinations.")
        case .save: return .text("Couldn’t save the destination. Try choosing it again.")
        case nil: return .text("Try connecting again or choose another destination.")
        }
    }
}
