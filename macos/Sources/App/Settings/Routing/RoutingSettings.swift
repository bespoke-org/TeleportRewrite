import DaemonClient
import SwiftUI

extension Route {
    nonisolated var title: String {
        switch self {
        case .selectedProxy: "Selected Proxy"
        case .direct: "Direct"
        case .block: "Block"
        }
    }

    static let scope =
        "New TCP connections use rule changes immediately. Existing connections may keep their route."

    static let directWarning =
        "Direct exposes your IP. VPN Kill Switch overrides Direct."
}
