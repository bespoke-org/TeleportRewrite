package struct Routing: Equatable, Decodable, Sendable {
    package let sources: [ProviderSource]
    package let localRules: [LocalRule]
    package let sourcesOmitted: Bool?
    package let unconfirmed: Bool?
    package var capabilities: Set<PortalCapability> = []

    private enum CodingKeys: String, CodingKey {
        case sources, unconfirmed
        case sourcesOmitted = "sources_omitted"
        case localRules = "local_rules"
    }
}

package struct ProviderSource: Equatable, Decodable, Sendable {
    package let source: RoutingSource
    package let portal: String?
    package let selected: Bool
}

package struct RoutingSource: Hashable, Codable, Sendable {
    package let id: String
    package let fetchedAtMs: UInt64
    package let policy: UInt32

    private enum CodingKeys: String, CodingKey {
        case id, policy
        case fetchedAtMs = "fetched_at_ms"
    }
}

package struct ProviderRules: Decodable, Sendable {
    package let rules: [ProviderRule]
    package let total: UInt32
}

package struct ProviderRule: Equatable, Decodable, Sendable {
    package let target: String
    package let kind: RuleKind
    package let route: Route

    package init(target: String, kind: RuleKind, route: Route) {
        self.target = target
        self.kind = kind
        self.route = route
    }
}

package enum RuleKind: String, Decodable, Sendable {
    case exact, subdomains, contains, geosite, geoip, ip, cidr, `protocol`
}

package enum LocalKind: String, CaseIterable, Codable, Sendable {
    case exact, subdomains, ip, cidr, geosite, geoip
}

package struct LocalRule: Hashable, Codable, Sendable {
    package let kind: LocalKind
    package let target: String
    package let route: Route

    package init(kind: LocalKind, target: String, route: Route) {
        self.kind = kind
        self.target = target
        self.route = route
    }
}

package enum Route: String, CaseIterable, Codable, Sendable {
    case selectedProxy = "selected_proxy"
    case direct, block
}

package struct RouteDecision: Equatable, Decodable, Sendable {
    package let route: Route?
    package let origin: RuleOrigin
    package let matched: String?
    package let overrides: Route?
    package let protected: Bool
    package let source: RoutingSource?
}

package enum RuleOrigin: String, Decodable, Sendable {
    case local, provider, `default`, xray, unknown
    case dependsOnIP = "depends_on_ip"
}
