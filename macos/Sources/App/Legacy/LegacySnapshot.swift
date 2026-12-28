import CryptoKit
import Darwin
import Foundation
import Security

nonisolated struct LegacySnapshot: Sendable {
    struct Portal: Equatable, Sendable {
        let link: String
        let name: String
    }

    struct Subscription: Equatable, Sendable {
        let url: String
        let name: String
    }

    let portals: [Portal]
    let subscriptions: [Subscription]
    let skipped: Int

    enum Failure: LocalizedError {
        case active, unreadable, keyUnavailable, incompatible

        var errorDescription: String? {
            switch self {
            case .active:
                "Disconnect and quit the original Teleport before importing."
            case .unreadable:
                "Couldn’t open the original Teleport’s encrypted snapshot."
            case .keyUnavailable:
                "The original key is missing or locked. If you have it, unlock Keychain and allow access."
            case .incompatible:
                "This version of Teleport can’t read the original snapshot format."
            }
        }
    }

    private static let directory = URL.applicationSupportDirectory.appending(
        path: "teleport", directoryHint: .isDirectory)

    static var detected: Bool { detected(in: directory) }

    static func detected(in directory: URL) -> Bool {
        (try? snapshot(in: directory, flags: O_EVTONLY)) != nil
    }

    private static func snapshot(in directory: URL, flags: Int32) throws -> FileHandle {
        let file = directory.appending(
            path: "sealed/app-snapshot/snapshot", directoryHint: .notDirectory)
        let fd = open(file.path, flags | O_NOFOLLOW_ANY | O_NONBLOCK | O_CLOEXEC)
        guard fd >= 0 else { throw Failure.unreadable }
        let handle = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        var info = stat()
        guard fstat(fd, &info) == 0, info.st_mode & S_IFMT == S_IFREG,
            info.st_uid == geteuid(), info.st_nlink == 1
        else { throw Failure.unreadable }
        return handle
    }

    private static func requireIdle(in directory: URL) throws {
        for marker in ["xray-tun-session.json", "system-proxy-snapshot.json"] {
            var info = stat()
            let file = directory.appending(path: marker, directoryHint: .notDirectory)
            guard lstat(file.path, &info) == -1, errno == ENOENT else { throw Failure.active }
        }
    }

    @concurrent
    static func load() async throws -> Self {
        try load(in: directory) {
            let query: [String: Any] = [
                kSecClass as String: kSecClassGenericPassword,
                kSecAttrService as String: "dev.x.teleport.configuration",
                kSecAttrAccount as String: "app-snapshot.key",
                kSecReturnData as String: true,
                kSecMatchLimit as String: kSecMatchLimitOne,
            ]
            var result: CFTypeRef?
            guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess else {
                return nil
            }
            return result as? Data
        }
    }

    static func load(in directory: URL, key: () -> Data?) throws -> Self {
        let file = try snapshot(in: directory, flags: O_RDONLY)
        try requireIdle(in: directory)
        let limit = 32 * 1024 * 1024
        guard let data = try? file.read(upToCount: limit + 1), data.count <= limit,
            let box = try? AES.GCM.SealedBox(combined: data)
        else { throw Failure.unreadable }
        try Task.checkCancellation()
        guard let bytes = key(), bytes.count == 32 else { throw Failure.keyUnavailable }
        try Task.checkCancellation()
        // A Keychain prompt can stay open while the original app reconnects.
        try requireIdle(in: directory)
        guard let clear = try? AES.GCM.open(box, using: SymmetricKey(data: bytes)) else {
            throw Failure.unreadable
        }
        guard let records = try? JSONDecoder().decode(Records.self, from: clear) else {
            throw Failure.incompatible
        }
        return records.snapshot
    }

    // One profile from an unknown build must not discard the rest of the snapshot.
    private struct Row<Value: Decodable>: Decodable {
        let value: Value?

        init(from decoder: Decoder) throws {
            value = try? Value(from: decoder)
        }
    }

    private struct Records: Decodable {
        let savedConnections: [Row<Connection>]
        let subscriptionSources: [Row<Source>]?

        var snapshot: LegacySnapshot {
            var subscriptions: [Subscription] = []
            var sources: Set<UUID> = []
            var portals: [Portal] = []
            var skipped = 0
            for row in subscriptionSources ?? [] {
                guard let source = row.value, let subscription = source.subscription else {
                    skipped += 1
                    continue
                }
                sources.insert(source.id)
                subscriptions.append(subscription)
            }
            for row in savedConnections {
                // Cached subscription entries are not standalone portals.
                if let source = row.value?.source {
                    if !sources.contains(source.subscriptionSourceID) { skipped += 1 }
                } else if let connection = row.value, let link = connection.configuration.link {
                    portals.append(Portal(link: link, name: connection.customName ?? ""))
                } else {
                    skipped += 1
                }
            }
            return LegacySnapshot(
                portals: portals, subscriptions: subscriptions, skipped: skipped)
        }
    }

    private struct Source: Decodable {
        let id: UUID
        let urlString: String
        let title: String?

        var subscription: Subscription? {
            guard urlString.hasPrefix("https://") || urlString.hasPrefix("http://"),
                let url = URL(string: urlString, encodingInvalidCharacters: false),
                url.host()?.isEmpty == false
            else { return nil }
            return Subscription(url: urlString, name: title ?? "")
        }
    }

    private struct Connection: Decodable {
        struct Origin: Decodable { let subscriptionSourceID: UUID }
        let source: Origin?
        let customName: String?
        let configuration: Configuration
    }

    private struct Configuration: Decodable {
        let rawLink: String
        let protocolType: String
        let security: String
        let allowsInsecureTLS: Bool?

        var link: String? {
            guard ["vless", "trojan", "hysteria", "shadowsocks"].contains(protocolType),
                allowsInsecureTLS != true
            else { return nil }
            if rawLink.hasPrefix("{") {
                // The daemon’s single-profile array parser keeps remarks and rejects profiles
                // that would otherwise expand one saved connection into several portals.
                guard
                    let object = try? JSONSerialization.jsonObject(with: Data(rawLink.utf8))
                        as? [String: Any], object["outbounds"] is [[String: Any]]
                else { return nil }
                return "[\(rawLink)]"
            }
            guard !rawLink.contains(where: \.isNewline), var url = URLComponents(string: rawLink),
                let scheme = url.scheme?.lowercased(), url.host?.isEmpty == false
            else { return nil }
            if protocolType == "shadowsocks", scheme == "ss" { return rawLink }
            if protocolType == "hysteria", scheme == "hy2" || scheme == "hysteria2" {
                return rawLink
            }
            guard scheme == protocolType, scheme == "vless" || scheme == "trojan" else {
                return nil
            }
            let items = url.queryItems ?? []
            // Legacy query names are case-sensitive. The daemon folds case, so an option
            // ignored by the original app could disable encryption or certificate checks.
            for item in items {
                switch item.name.lowercased() {
                case "insecure", "allowinsecure":
                    guard ["0", "false"].contains(item.value?.lowercased()) else { return nil }
                case "fm" where scheme == "trojan": return nil
                default: break
                }
            }
            let options = items.filter { $0.name.lowercased() == "security" }
            if options.isEmpty {
                // Legacy defaults to TLS; the daemon defaults to unencrypted transport.
                guard security == "tls" else { return nil }
                url.percentEncodedQuery =
                    (url.percentEncodedQuery.map { $0 + "&" } ?? "") + "security=tls"
                return url.string
            }
            guard options.count == 1, options[0].name == "security",
                options[0].value?.lowercased() == security,
                security == "tls" || security == "reality"
            else { return nil }
            return rawLink
        }
    }
}
