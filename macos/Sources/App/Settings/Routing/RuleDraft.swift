import DaemonClient
import Foundation
import Network

struct RuleDraft {
    var kind: LocalKind = .exact
    var target = ""
    var route: Route = .selectedProxy

    static func displayDomain(_ ascii: String) -> String {
        guard ascii.contains("--"), ascii.lowercased().contains("xn--") else { return ascii }
        var parts = URLComponents()
        parts.host = ascii
        guard let decoded = parts.host, domain(decoded) == ascii.lowercased() else { return ascii }
        return decoded
    }

    // Match the daemon’s stored ASCII spelling for duplicate checks, including IDNs.
    static func domain(_ input: String) -> String? {
        var parts = URLComponents()
        parts.host = input.trimmingCharacters(in: .whitespacesAndNewlines)
        guard var name = parts.encodedHost?.lowercased() else { return nil }
        if name.hasSuffix(".") { name.removeLast() }
        let labels = name.split(separator: ".", omittingEmptySubsequences: false)
        guard name.utf8.count <= 253, let last = labels.last, !last.allSatisfy(\.isNumber),
            labels.allSatisfy({ part in
                (1...63).contains(part.utf8.count) && part.first != "-" && part.last != "-"
                    && part.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-") }
            })
        else { return nil }
        return name
    }

    func rule() -> LocalRule? {
        let input = target.trimmingCharacters(in: .whitespacesAndNewlines)
        let value: String
        switch kind {
        case .exact, .subdomains:
            guard let name = Self.domain(input) else { return nil }
            value = name
        case .ip, .cidr:
            guard IPNetwork(input, kind) != nil else { return nil }
            value = input
        case .geosite, .geoip:
            guard !input.isEmpty, input.utf8.count <= 128,
                input.allSatisfy({ $0.isASCII && !$0.isWhitespace && $0 != ":" })
            else { return nil }
            value = input.lowercased()
        }
        return LocalRule(kind: kind, target: value, route: route)
    }
}

extension LocalKind {
    var title: String {
        switch self {
        case .exact: "Exact Domain"
        case .subdomains: "With Subdomains"
        case .geosite: "GeoSite"
        case .geoip: "GeoIP"
        case .ip: "IP Address"
        case .cidr: "CIDR"
        }
    }
}

extension Routing {
    func matching(_ rule: LocalRule) -> LocalRule? {
        if let network = IPNetwork(rule.target, rule.kind) {
            // The daemon normalizes IPv6 spelling. A host and its /32 or /128 are the same match.
            return localRules.first { IPNetwork($0.target, $0.kind) == network }
        }
        return localRules.first { $0.kind == rule.kind && $0.target == rule.target }
    }
}

private struct IPNetwork: Equatable {
    let address: Data
    let prefix: Int

    init?(_ target: String, _ kind: LocalKind) {
        guard kind == .ip || kind == .cidr else { return nil }
        let parts = target.split(separator: "/", omittingEmptySubsequences: false)
        guard parts.count == (kind == .ip ? 1 : 2) else { return nil }
        let host = String(parts[0])
        guard !host.contains("%"), !host.contains("\0") else { return nil }
        // Network accepts abbreviated, octal and zero-padded IPv4 addresses, including IPv6 tails.
        if host.contains(".") {
            guard let tail = host.split(separator: ":").last, let v4 = IPv4Address(String(tail)),
                v4.rawValue.map(String.init).joined(separator: ".") == tail
            else { return nil }
        }
        if let v6 = IPv6Address(host), !v6.isIPv4Mapped {
            address = v6.rawValue
        } else if host.contains("."), let v4 = IPv4Address(host) {
            address = v4.rawValue
        } else {
            return nil
        }
        let bits = address.count * 8
        if kind == .ip {
            prefix = bits
            return
        }
        guard let length = Int(parts[1]), String(length) == parts[1], (0...bits).contains(length)
        else { return nil }
        prefix = length
        // Reject nonzero host bits rather than silently widening a Direct exception.
        for (index, byte) in address.enumerated() where index * 8 + 8 > length {
            guard byte << max(0, length - index * 8) == 0 else { return nil }
        }
    }
}
