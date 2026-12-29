import Foundation

package enum ConnectionStage: String, Decodable, Sendable {
    case disconnected, connecting, connected, disconnecting, reconnecting
    case waitingForNetwork = "waiting_for_network"
}

package enum RunMode: String, Codable, Sendable {
    case tun, proxy, unknown

    // Keep observing a newer daemon even if it introduces a mode we cannot confirm as VPN.
    package init(from decoder: Decoder) throws {
        let value = try decoder.singleValueContainer().decode(String.self)
        self = Self(rawValue: value) ?? .unknown
    }
}

package struct DaemonFailure: Equatable, Decodable, LocalizedError, Sendable {
    // Only codes with dedicated handling in the app need a case.
    package enum Code: String, Sendable {
        case conflict
        case invalidRequest = "invalid_request"
        case notFound = "not_found"
        case permissionDenied = "permission_denied"
        case coreExitedEarly = "core_exited_early"
        case helperUnavailable = "helper_unavailable"
    }

    private let rawCode: String?
    package var code: Code? { rawCode.flatMap(Code.init(rawValue:)) }
    package let message: String
    private let reason: String?
    package let missingLocalGroup: String?
    package var missingProviderGroup: Bool { reason == "missing_provider_group" }
    package var errorDescription: String? { message }

    private enum CodingKeys: CodingKey { case code, message, detail }
    private enum DetailKeys: CodingKey { case reason, kind, target }

    package init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        rawCode = try values.decodeIfPresent(String.self, forKey: .code)
        message = try values.decode(String.self, forKey: .message)
        // The protocol also permits diagnostic details with other JSON shapes.
        let detail = try? values.nestedContainer(keyedBy: DetailKeys.self, forKey: .detail)
        reason = try? detail?.decode(String.self, forKey: .reason)
        if reason == "missing_local_group",
            let kind = try? detail?.decode(LocalKind.self, forKey: .kind),
            kind == .geosite || kind == .geoip,
            let target = try? detail?.decode(String.self, forKey: .target)
        {
            missingLocalGroup = "\(kind == .geosite ? "GeoSite" : "GeoIP") “\(target)”"
        } else {
            missingLocalGroup = nil
        }
    }

    package var isConnectionInterrupted: Bool {
        code == .coreExitedEarly && reason == "connection_interrupted"
    }

    package var isXrayUnavailable: Bool {
        rawCode == "datapath_unavailable" && reason == "xray_unavailable"
    }

    package var isRoutingNotApplied: Bool {
        rawCode == "datapath_unavailable" && reason == "routing_not_applied"
    }

    package var isRoutingBusy: Bool { code == .conflict && reason == "routing_busy" }

    package var isProtectionFailure: Bool { reason == "kill_switch_setup" }

    package var isRouteUnavailable: Bool { reason == "route_unavailable" }

    package var isRouteConflict: Bool {
        guard code == .conflict else { return false }
        if let reason { return reason == "route_conflict" }
        let prefix = "A different route already exists for "
        return message.hasPrefix(prefix) && message.count > prefix.count
    }

    package var isHelperVersionMismatch: Bool {
        guard code == .helperUnavailable else { return false }
        if let reason { return reason == "helper_version_mismatch" }
        // Older daemons only supplied the two versions in the handshake error.
        return message.wholeMatch(
            of: /Helper protocol version mismatch: helper=[0-9]+, daemon=[0-9]+/) != nil
    }
}

package enum KillSwitch: String, Decodable, Sendable {
    case enabled, armed, unknown
}

package struct ConnectionSnapshot: Equatable, Decodable, Sendable {
    package var killSwitch: KillSwitch?
    package let stage: ConnectionStage
    package let mode: RunMode?
    package let nodeID: String?
    package let lastError: DaemonFailure?

    package var isVPNConnected: Bool { stage == .connected && mode == .tun }

    private enum CodingKeys: String, CodingKey {
        case stage, mode
        case killSwitch = "kill_switch"
        case nodeID = "node_id"
        case lastError = "last_error"
    }
}

package enum DaemonStatus: Equatable, Sendable {
    case checking
    case unavailable
    case reported(ConnectionSnapshot)

    package var snapshot: ConnectionSnapshot? {
        if case .reported(let snapshot) = self { return snapshot }
        return nil
    }

    package var stage: ConnectionStage? { snapshot?.stage }
    package var isRecoveringVPN: Bool {
        snapshot?.mode == .tun && (stage == .waitingForNetwork || stage == .reconnecting)
    }
    package var isAvailable: Bool { snapshot != nil }
    package var isVPNConnected: Bool { snapshot?.isVPNConnected == true }
    package var connectedVPNNodeID: String? { isVPNConnected ? snapshot?.nodeID : nil }
}

package struct Destination: Identifiable, Equatable, Decodable, Sendable {
    package struct Source: Equatable, Codable, Sendable {
        private let kind: String
        package let id: String?

        package static let manual = Self(kind: "manual", id: nil)
        package static func subscription(_ id: String) -> Self {
            Self(kind: "subscription", id: id)
        }
    }

    package let id: String
    package var name: String
    package var source: Source?
    package var `protocol`: String?
    package var endpoint: String?
    package var shareable: Bool?
}

package struct ProbeResult: Equatable, Decodable, Sendable {
    package let nodeID: String
    package let milliseconds: UInt32?
    private let error: Failure?

    private struct Failure: Decodable, Equatable, Sendable {
        let code: String
    }

    // Local failures and obsolete configurations are not cached by the daemon.
    package var isMeasurement: Bool {
        switch error?.code {
        case "datapath_unavailable", "conflict", "not_found": false
        default: true
        }
    }

    private enum CodingKeys: String, CodingKey {
        case nodeID = "node_id"
        case milliseconds = "ttfb_ms"
        case error
    }
}

package struct DestinationList: Equatable, Sendable {
    package let nodes: [Destination]
    package var savedNodeID: String?
    package var subscriptions: [PortalSubscription] = []
    package var capabilities: Set<PortalCapability> = []
    package var probes: [String: ProbeResult] = [:]
}

package struct SubscriptionUsage: Equatable, Decodable, Sendable {
    package let usedBytes: Int64?
    package let totalBytes: Int64?
    package let expiresAt: Date?

    private enum CodingKeys: String, CodingKey {
        case usedBytes = "used_bytes"
        case totalBytes = "total_bytes"
        case expiresAt = "expires_at_ms"
    }

    package init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        usedBytes = try fields.decodeIfPresent(Int64.self, forKey: .usedBytes)
        totalBytes = try fields.decodeIfPresent(Int64.self, forKey: .totalBytes)
        expiresAt = try fields.decodeIfPresent(Double.self, forKey: .expiresAt)
            .map { Date(timeIntervalSince1970: $0 / 1000) }
    }
}

package struct PortalSubscription: Identifiable, Equatable, Decodable, Sendable {
    package let id: String
    package let host: String?
    package let nodeCount: Int
    package let updated: Date?
    package let announcement: String?
    package let usage: SubscriptionUsage?
    package var profileTitle: String?
    package var supportURL: URL?
    package var accountURL: URL?
    package var fetchedAtMs: UInt64?
}

extension PortalSubscription {
    private enum CodingKeys: String, CodingKey {
        case id, url, announcement, usage
        case profileTitle = "profile_title"
        case supportURL = "support_url"
        case accountURL = "profile_web_page_url"
        case nodeCount = "node_count"
        case fetchedAt = "fetched_at_ms"
    }

    package init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        id = try fields.decode(String.self, forKey: .id)
        // The feed URL may contain credentials. Only the host belongs in the app's catalog.
        let url = try fields.decode(String.self, forKey: .url)
        host = URLComponents(string: url)?.host
        profileTitle = try fields.decodeIfPresent(String.self, forKey: .profileTitle)
        func providerURL(_ key: CodingKeys) -> URL? {
            guard let raw = try? fields.decode(String.self, forKey: key),
                let link = URL(string: raw, encodingInvalidCharacters: false),
                let scheme = link.scheme?.lowercased(), scheme == "https" || scheme == "http",
                link.host()?.isEmpty == false, link.user() == nil, link.password() == nil
            else { return nil }
            return link
        }
        supportURL = providerURL(.supportURL)
        accountURL = providerURL(.accountURL)
        usage = try fields.decodeIfPresent(SubscriptionUsage.self, forKey: .usage)
        announcement = try fields.decodeIfPresent(String.self, forKey: .announcement)
        nodeCount = try fields.decode(Int.self, forKey: .nodeCount)
        fetchedAtMs = try fields.decodeIfPresent(UInt64.self, forKey: .fetchedAt)
        updated = fetchedAtMs.map { Date(timeIntervalSince1970: Double($0) / 1000) }
    }
}

package enum PortalCapability: String, Sendable {
    case probe
    case probeCache = "probe_cache"
    case nodeImport = "node_import"
    case subscriptions
    case subscriptionFetch = "subscription_fetch"
    case importLinkIfMissing = "import_link_if_missing"
    case importLegacyPortal = "import_legacy_portal"
    case importSubscriptionIfMissing = "import_subscription_if_missing"
    case getRouting = "get_routing"
    case setRoutingSource = "set_routing_source"
    case listProviderRules = "list_provider_rules"
    case addLocalRule = "add_local_rule"
    case removeLocalRules = "remove_local_rules"
    case checkDomain = "check_domain"
    case portalSharing = "portal_sharing"
    case killSwitch = "kill_switch"
    case portalDeletion = "portal_deletion"
}

package struct PortalTarget: Encodable, Sendable {
    package enum Kind: String, Encodable, Sendable {
        case portal, subscription
    }

    package let kind: Kind
    package let id: String

    package init(_ kind: Kind, id: String) {
        self.kind = kind
        self.id = id
    }
}

package enum PortalResult: Equatable, Sendable {
    case nodesImported([String])
    case subscriptionAdded(String)
    case subscriptionRefreshed(hasWarning: Bool)
    case nodeDeleted(String)
    case subscriptionDeleted(String)
}

package enum PortalChange: Sendable {
    case importNode(String)
    case addSubscription(String)
    case refreshSubscription(String)
    case deleteNode(String)
    case deleteSubscription(String)

    var requiredCapability: PortalCapability {
        switch self {
        case .importNode: .nodeImport
        case .addSubscription, .refreshSubscription: .subscriptionFetch
        case .deleteNode, .deleteSubscription: .portalDeletion
        }
    }
}

package enum ConnectionChange: Equatable, Sendable {
    case save(String)
    case switchTo(String)
    case connect(String)
    case disconnect
}
