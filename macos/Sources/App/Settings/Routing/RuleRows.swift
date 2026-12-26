import DaemonClient
import Foundation

nonisolated enum RuleSelection: Hashable {
    case local(LocalRule)
    case provider(Int)

    var localRule: LocalRule? {
        guard case .local(let rule) = self else { return nil }
        return rule
    }
}

extension Set where Element == RuleSelection {
    var localRules: [LocalRule] { compactMap(\.localRule) }
}

struct RuleRows {
    let items: [Row]
    var count: Int { items.count }

    nonisolated struct Row: Identifiable {
        let id: RuleSelection
        let value: ProviderRule
        let target: String
        var route: String { value.route.title }
        var source: String { id.localRule == nil ? "Provider" : "Local" }

        @MainActor init(id: RuleSelection, value: ProviderRule) {
            self.id = id
            self.value = value
            target =
                switch value.kind {
                case .exact: RuleDraft.displayDomain(value.target)
                case .subdomains: "*." + RuleDraft.displayDomain(value.target)
                case .ip, .cidr: value.target
                case .geosite: "geosite:\(value.target)"
                case .geoip: "geoip:\(value.target)"
                case .contains: "keyword:\(value.target)"
                case .protocol: "protocol:\(value.target)"
                }
        }

        var asciiHint: String? {
            switch value.kind {
            case .exact: target == value.target ? nil : value.target
            case .subdomains: target == "*." + value.target ? nil : "*." + value.target
            default: nil
            }
        }

        var description: String {
            value.kind == .subdomains
                ? String(target.dropFirst(2)) + " and all its subdomains" : target
        }
    }

    init(local: [LocalRule], provider: [ProviderRule], sort: KeyPathComparator<Row>? = nil) {
        var rows = local.map { rule in
            Row(
                id: .local(rule),
                value: ProviderRule(
                    target: rule.target, kind: rule.kind.match, route: rule.route))
        }
        // Keep original offsets even for identical provider rows.
        rows.append(
            contentsOf: provider.enumerated().lazy.map {
                Row(id: .provider($0.offset), value: $0.element)
            })
        if let sort { rows.sort(using: sort) }
        items = rows
    }

    func index(of selection: RuleSelection?) -> Int? {
        guard let selection else { return nil }
        return items.firstIndex { $0.id == selection }
    }
}

extension LocalKind {
    fileprivate var match: RuleKind {
        switch self {
        case .exact: .exact
        case .subdomains: .subdomains
        case .geosite: .geosite
        case .geoip: .geoip
        case .ip: .ip
        case .cidr: .cidr
        }
    }
}
