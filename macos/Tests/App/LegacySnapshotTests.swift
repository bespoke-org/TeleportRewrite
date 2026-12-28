import CryptoKit
import Foundation
import Testing

@testable import TeleportMenuBar

final class LegacySnapshotTests {
    // Avoid the /var symlink in the system temporary directory (O_NOFOLLOW_ANY).
    private let directory = URL(filePath: "/private/tmp").appending(
        path: UUID().uuidString, directoryHint: .isDirectory)
    private let key = SymmetricKey(size: .bits256)
    private var bytes: Data { key.withUnsafeBytes { Data($0) } }
    private var file: URL { directory.appending(path: "sealed/app-snapshot/snapshot") }

    init() throws {
        try FileManager.default.createDirectory(
            at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
    }

    deinit { try? FileManager.default.removeItem(at: directory) }

    @discardableResult
    private func seal(_ json: String = #"{"savedConnections":[]}"#) throws -> Data {
        let box = try AES.GCM.seal(Data(json.utf8), using: key)
        let data = try #require(box.combined)
        try data.write(to: file)
        return data
    }

    @Test func importsManualLinksAndOriginalSourcesWithoutChangingTheSnapshot() throws {
        let sealed = try seal(
            #"""
            {
              "savedConnections": [
                {"customName":"Home","configuration":{"protocolType":"trojan","security":"tls",
                  "rawLink":"trojan://demo@home.example.invalid:443?type=ws&path=%2Fa#Original"}},
                {"configuration":{"protocolType":"vless","security":"tls",
                  "rawLink":"vless://00000000-0000-0000-0000-000000000001@edge.example.invalid:443?security=tls"}},
                {"source":{"subscriptionSourceID":"00000000-0000-0000-0000-000000000002"},
                  "configuration":{"protocolType":"trojan","security":"tls",
                    "rawLink":"trojan://demo@cached.example.invalid:443"}}
              ],
              "subscriptionSources":[
                {"id":"00000000-0000-0000-0000-000000000002","title":"Work",
                 "urlString":"https://feed.example.invalid/test?q=a%2Bb&n=2"}
              ],
              "connectsOnLaunch":true
            }
            """#)
        #expect(LegacySnapshot.detected(in: directory))
        let snapshot = try LegacySnapshot.load(in: directory) { bytes }
        #expect(
            snapshot.portals == [
                .init(
                    link:
                        "trojan://demo@home.example.invalid:443?type=ws&path=%2Fa&security=tls#Original",
                    name: "Home"),
                .init(
                    link:
                        "vless://00000000-0000-0000-0000-000000000001@edge.example.invalid:443?security=tls",
                    name: ""),
            ])
        #expect(
            snapshot.subscriptions == [
                .init(url: "https://feed.example.invalid/test?q=a%2Bb&n=2", name: "Work")
            ])
        #expect(snapshot.skipped == 0)
        #expect(try Data(contentsOf: file) == sealed)
        #expect(
            try FileManager.default.contentsOfDirectory(
                atPath: file.deletingLastPathComponent().path) == ["snapshot"])
    }

    @Test func countsUnknownOrAmbiguousRowsAndKeepsSingleXrayProfilesIntact() throws {
        let profile =
            #"{"remarks":"Example","outbounds":[{"protocol":"hysteria","settings":{"address":"example.invalid","port":443,"version":2},"streamSettings":{"network":"hysteria","security":"tls","hysteriaSettings":{"version":2,"auth":"demo"}}}]}"#
        let encoded = String(decoding: try JSONEncoder().encode(profile), as: UTF8.self)
        try seal(
            #"""
            {"savedConnections":[
              null,
              {"configuration":{"protocolType":"wireguard","security":"none","rawLink":"[Interface]"}},
              {"configuration":{"protocolType":"future","security":"tls","rawLink":"future://example.invalid"}},
              {"configuration":{"protocolType":"trojan","security":"tls","rawLink":"trojan://demo@example.invalid:443?security=none"}},
              {"configuration":{"protocolType":"trojan","security":"tls","rawLink":"trojan://demo@example.invalid:443\ntrojan://demo@two.example.invalid:443"}},
              {"configuration":{"protocolType":"hysteria","security":"tls","rawLink":\#(encoded)}}
            ],"subscriptionSources":[
              {"id":"00000000-0000-0000-0000-000000000003","urlString":"file:///example.invalid"}
            ]}
            """#)
        let snapshot = try LegacySnapshot.load(in: directory) { bytes }
        #expect(snapshot.portals == [.init(link: "[\(profile)]", name: "")])
        #expect(snapshot.subscriptions.isEmpty)
        #expect(snapshot.skipped == 6)
    }

    @Test(arguments: ["Security=none", "security=tls&SECURITY=none", "allowinsecure=1"])
    func rejectsOptionsTheLegacyParserWouldIgnore(query: String) throws {
        try seal(
            #"""
            {"savedConnections":[{"configuration":{"protocolType":"trojan","security":"tls",
              "rawLink":"trojan://demo@example.invalid:443?\#(query)"}}]}
            """#)
        let snapshot = try LegacySnapshot.load(in: directory) { bytes }
        #expect(snapshot.portals.isEmpty)
        #expect(snapshot.skipped == 1)
    }

    @Test func requiresTheGrantedKeyAndAuthenticatedContents() throws {
        var sealed = try seal()
        for invalid in [nil, Data(count: 16)] {
            #expect(throws: LegacySnapshot.Failure.keyUnavailable) {
                try LegacySnapshot.load(in: directory) { invalid }
            }
        }
        sealed[0] ^= 1
        try sealed.write(to: file)
        #expect(throws: LegacySnapshot.Failure.unreadable) {
            try LegacySnapshot.load(in: directory) { bytes }
        }
        try seal(#"{"other":"unknown"}"#)
        #expect(throws: LegacySnapshot.Failure.incompatible) {
            try LegacySnapshot.load(in: directory) { bytes }
        }
    }

    @Test(arguments: ["snapshot", "sealed"])
    func rejectsSymbolicLinksBeforeRequestingAccess(component: String) throws {
        try seal()
        let path = component == "snapshot" ? file : directory.appending(path: "sealed")
        let original = directory.appending(path: "original")
        try FileManager.default.moveItem(at: path, to: original)
        try FileManager.default.createSymbolicLink(at: path, withDestinationURL: original)
        #expect(!LegacySnapshot.detected(in: directory))
        #expect(throws: LegacySnapshot.Failure.unreadable) {
            try LegacySnapshot.load(in: directory) {
                Issue.record("Unexpected key request")
                return nil
            }
        }
    }

    @Test(arguments: ["xray-tun-session.json", "system-proxy-snapshot.json"])
    func blocksRecoveryMarkersEvenDuringTheKeychainPrompt(marker: String) throws {
        try seal()
        let url = directory.appending(path: marker)
        #expect(throws: LegacySnapshot.Failure.active) {
            try LegacySnapshot.load(in: directory) {
                #expect(FileManager.default.createFile(atPath: url.path, contents: nil))
                return bytes
            }
        }
        #expect(throws: LegacySnapshot.Failure.active) {
            try LegacySnapshot.load(in: directory) {
                Issue.record("Unexpected key request")
                return nil
            }
        }
    }
}
