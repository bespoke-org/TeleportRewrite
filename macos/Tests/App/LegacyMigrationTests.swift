import DaemonClient
import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
struct LegacyMigrationTests {
    private let source = LegacySnapshot(
        portals: [.init(link: "test", name: "Home")],
        subscriptions: [.init(url: "https://example.invalid", name: "Work")], skipped: 0)

    @Test func firstLaunchAndManualRetry() throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        func migration(snapshot: Bool = true, helper: Bool = false) -> LegacyMigration? {
            LegacyMigration(snapshot: snapshot, helper: helper, defaults: defaults)
        }
        #expect(migration(snapshot: false) == nil)
        let first = try #require(migration())
        #expect(first.shouldOffer)
        first.markOffered()
        let retry = try #require(migration())
        #expect(!retry.shouldOffer && retry.hasSnapshot)
        retry.finishImport()
        #expect(migration() == nil)
        #expect(defaults.object(forKey: "animateMenuBarIcon") == nil)
        #expect(defaults.object(forKey: "connectOnLaunch") == nil)
        let leftover = try #require(migration(helper: true))
        #expect(leftover.hasHelper && !leftover.hasSnapshot && !leftover.shouldOffer)
    }

    @Test func helperAloneIsActionableAndExistingSettingsWin() throws {
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        defaults.set(true, forKey: "animateMenuBarIcon")
        let helper = try #require(
            LegacyMigration(snapshot: false, helper: true, defaults: defaults))
        #expect(helper.shouldOffer && !helper.hasSnapshot)
        let migration = try #require(
            LegacyMigration(snapshot: true, helper: true, defaults: defaults))
        migration.finishImport()
        #expect(defaults.bool(forKey: "animateMenuBarIcon"))
    }

    @Test func interruptedImportStopsBeforeFetchAndRetryKeepsDuplicate() async throws {
        var saved = 0
        var checks = 0
        do {
            _ = try await LegacyImport.run(source) {
                checks += 1
                if checks == 2 { throw UpdateError.disconnect }
            } save: { _ in
                saved += 1
                return (true, false)
            }
            Issue.record("Ignored recovery state")
        } catch UpdateError.disconnect {}
        #expect(saved == 1)
        let result = try await LegacyImport.run(source) {
        } save: { entry in
            if case .portal = entry { return (false, false) }
            return (true, false)
        }
        #expect(result == .init(added: 1, existing: 1))
        #expect(result.complete)
    }

    @Test func oversizedEntryDoesNotBlockLaterImports() async throws {
        let result = try await LegacyImport.run(source) {
        } save: { entry in
            if case .portal = entry { throw DaemonProtocolError.invalidLength }
            return (true, false)
        }
        #expect(result == .init(added: 1, skipped: 1))
        #expect(!result.complete)
    }

    @Test func unsupportedRecordsAndWarningsPreventAutomaticCompletion() async throws {
        let partial = LegacySnapshot(
            portals: source.portals, subscriptions: source.subscriptions, skipped: 1)
        let failure = try JSONDecoder().decode(
            DaemonFailure.self, from: Data(#"{"code":"invalid_request","message":"test"}"#.utf8))
        let result = try await LegacyImport.run(partial) {
        } save: { entry in
            if case .portal = entry { throw failure }
            return (true, true)
        }
        #expect(result == .init(added: 1, skipped: 2, warnings: 1))
        #expect(!result.complete)
    }
}
