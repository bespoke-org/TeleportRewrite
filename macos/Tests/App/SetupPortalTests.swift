import DaemonClient
import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
struct SetupPortalTests {
    private let daemon = TestDaemon()
    private let portal = "trojan://fake@portal.test:443?tls=1#Home Office"
    private let subscription = "https://example.invalid/feed?token=private"
    private let op = "import_link_if_missing"

    private func withStore(_ test: (PortalStore) async throws -> Void) async throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        try await daemon.start(snapshot: #""stage":"disconnected""#)
        try await test(PortalStore(client: daemon.client, defaults: defaults))
    }

    @Test func onePortalAtATimePreservesNamesAndSelection() async throws {
        daemon.linkImport = #"{"result":"nodes_imported","ids":["oslo"]}"#
        try await withStore { store in
            let key = Destination.nameKey("oslo")
            store.rename(key, to: "Home")
            var changes = 0
            store.onChange = { changes += 1 }
            let adding = Task.immediate { await store.addFromSetup("  \(portal)\n") }
            #expect(store.busy)
            #expect(
                await store.addFromSetup(subscription)
                    == .failure("Portals are busy. Try again shortly."))
            daemon.savedDestination("warsaw")
            #expect(await adding.value == .success(warning: nil))
            #expect(!store.busy)
            daemon.linkImport = #"{"result":"nodes_imported","ids":[]}"#
            daemon.savedDestination("warsaw")
            #expect(await store.addFromSetup(portal) == .success(warning: nil))
            #expect(store.list?.savedNodeID == "warsaw")
            #expect(store.names[key] == "Home")
            #expect(store.notice == nil)
            #expect(changes == 2 && store.catalogRevision == 2)
            #expect(daemon.commands == [op, op])
        }
    }

    @Test func subscriptionRetryAfterUnconfirmedReplyKeepsPartialWarningPrivate() async throws {
        daemon.subscriptions =
            #"[{"id":"sub","url":"https://example.invalid/feed","node_count":1}]"#
        daemon.linkImport = #"{"result":"nodes_imported","ids":[]}"#
        try await withStore { store in
            let key = PortalSubscription.nameKey("sub")
            store.rename(key, to: "Work")
            daemon.savedDestination("warsaw")
            guard case .failure = await store.addFromSetup(subscription) else {
                Issue.record("Accepted a portal response for a subscription")
                return
            }
            #expect(store.list?.subscriptions.first?.id == "sub")
            daemon.linkImport = #"{"result":"subscription_already_present","warning":"private"}"#
            daemon.savedDestination("warsaw")
            let result = await store.addFromSetup(subscription)
            guard case .success(let warning?) = result else {
                Issue.record("Missing partial import warning")
                return
            }
            #expect(!warning.contains("private"))
            #expect(store.names[key] == "Work")
            #expect(store.notice == nil)
            #expect(daemon.commands == [op, op])
        }
    }

    @Test func failedReloadDoesNotUndoConfirmedAddOrChangeSettingsNotice() async throws {
        daemon.linkImport = #"{"result":"subscription_added","id":"sub"}"#
        try await withStore { store in
            daemon.savedDestination("warsaw")
            await store.load()
            daemon.errors["list_nodes"] = #"{"code":"io","message":"private"}"#
            let result = await store.addFromSetup(subscription)
            guard case .success(let warning?) = result else {
                Issue.record("Expected a reload warning after a successful add")
                return
            }
            #expect(!warning.contains("private"))
            #expect(store.notice == nil && !store.busy)
            #expect(store.list?.savedNodeID == "warsaw")
            #expect(daemon.commands == [op, "list_nodes"])
        }
    }

    @Test func onlyOneLinkAndNoFallbackToOtherImports() async throws {
        daemon.supportsNodeImport = true
        daemon.supportsRefresh = true
        daemon.subscriptionImport = #"{"result":"subscription_already_present"}"#
        daemon.legacyPortalImport = #"{"result":"nodes_imported","ids":[]}"#
        try await withStore { store in
            for invalid in [
                " ", "file:///private", "https:///feed", "{}", "\(portal)\n\(portal)",
                "\(subscription) \(portal)",
            ] {
                #expect(
                    await store.addFromSetup(invalid)
                        == .failure("Paste one portal link or subscription URL."))
            }
            for link in [subscription, portal] {
                #expect(
                    await store.addFromSetup(link)
                        == .failure("Update Teleport’s background service to add a portal."))
            }
            #expect(daemon.commands.isEmpty)
            daemon.linkImport = #"{"result":"subscription_added","id":"sub"}"#
            daemon.errors[op] = #"{"code":"invalid_request","message":"private"}"#
            let result = await store.addFromSetup(subscription)
            #expect(
                result
                    == .failure("Couldn’t add the subscription. Check its URL and your connection.")
            )
            #expect(daemon.commands == [op])
            #expect(store.notice == nil && !store.busy)
        }
    }
}
