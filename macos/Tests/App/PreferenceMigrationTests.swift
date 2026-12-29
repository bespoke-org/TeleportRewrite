import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
struct PreferenceMigrationTests {
    private let migration = PreferenceMigration(
        oldDomain: "LegacyTests.\(UUID())", newDomain: "MenuTests.\(UUID())")
    private let app = URL(filePath: "/tmp/Test.app")

    private func withDefaults(_ test: @MainActor (UserDefaults, UserDefaults) async -> Void)
        async throws
    {
        let old = try #require(UserDefaults(suiteName: migration.oldDomain))
        let current = try #require(UserDefaults(suiteName: migration.newDomain))
        defer {
            old.removePersistentDomain(forName: migration.oldDomain)
            current.removePersistentDomain(forName: migration.newDomain)
        }
        await test(old, current)
    }

    @discardableResult
    private func launch(_ defaults: UserDefaults, servicesRemoved: Bool = true) async -> Bool {
        await migration.run(
            in: defaults, bundleID: migration.newDomain, bundleURL: app, environment: [:]
        ) { servicesRemoved }
    }

    @Test func onlyAnEmptyFirstLaunchOffersSetup() async throws {
        try await withDefaults { _, current in
            #expect(await !launch(current, servicesRemoved: false))
            #expect(await launch(current))
            #expect(await !launch(current))
        }
        try await withDefaults { old, current in
            old.set("Ice", forKey: "appIcon")
            #expect(await !launch(current))
        }
        try await withDefaults { _, current in
            current.set(false, forKey: "connectOnLaunch")
            #expect(await !launch(current))
        }
    }

    @Test func blockedLaunchDoesNotFreezeTheOldAutoConnectPreference() async throws {
        try await withDefaults { old, current in
            old.set(true, forKey: "connectOnLaunch")
            await launch(current, servicesRemoved: false)
            #expect((current.persistentDomain(forName: migration.newDomain) ?? [:]).isEmpty)
            old.set(false, forKey: "connectOnLaunch")
            await launch(current)
            #expect(current.object(forKey: "connectOnLaunch") as? Bool == false)
        }
    }

    @Test func copiesOnlyUserSettingsAndLeavesTheOldDomainIntact() async throws {
        try await withDefaults { old, current in
            var settings: [String: Any] = [
                "connectOnLaunch": true, "animateMenuBarIcon": false, "settingsPage": "portals",
                "appIcon": "Mango", "appIconAppearance": "Dark",
                "favouriteDestinationIDs": ["west", "east"], "portalNames": ["node.east": "Work"],
            ]
            let legacy = settings.merging([
                "appIconDark": true, "appIconModified": 1.0, "InstallerSigningTeam": "Test",
                "AppleIconAppearanceTheme": "RegularDark", "unrelated": "ignored",
            ]) { first, _ in first }
            old.setPersistentDomain(legacy, forName: migration.oldDomain)
            await launch(current)

            settings["didMigrateRewritePreferences"] = true
            let saved = current.persistentDomain(forName: migration.newDomain)
            let original = old.persistentDomain(forName: migration.oldDomain)
            #expect(saved as NSDictionary? == settings as NSDictionary)
            #expect(original as NSDictionary? == legacy as NSDictionary)
        }
    }

    @Test func respectsExistingValuesAndLaterRemovals() async throws {
        try await withDefaults { old, current in
            old.set(true, forKey: "connectOnLaunch")
            old.set(["west"], forKey: "favouriteDestinationIDs")
            old.set(["node.west": "Work"], forKey: "portalNames")
            current.set(false, forKey: "connectOnLaunch")
            current.set([], forKey: "favouriteDestinationIDs")
            await launch(current)

            #expect(current.object(forKey: "connectOnLaunch") as? Bool == false)
            #expect(current.stringArray(forKey: "favouriteDestinationIDs") == [])
            #expect(
                current.dictionary(forKey: "portalNames") as? [String: String] == [
                    "node.west": "Work"
                ])
            current.removeObject(forKey: "portalNames")
            await launch(current)
            #expect(current.object(forKey: "portalNames") == nil)
        }
    }

    @Test func firstLaunchWithoutOldPreferencesStillCompletesMigration() async throws {
        try await withDefaults { old, current in
            await launch(current)
            old.set(true, forKey: "connectOnLaunch")
            await launch(current)
            #expect(current.object(forKey: "connectOnLaunch") == nil)
        }
    }

    @Test func rejectsMalformedPreferences() async throws {
        try await withDefaults { old, current in
            old.set("yes", forKey: "connectOnLaunch")
            old.set(1, forKey: "animateMenuBarIcon")
            old.set("invalid", forKey: "appIcon")
            old.set(["node.west": 42], forKey: "portalNames")
            await launch(current)
            #expect(current.object(forKey: "connectOnLaunch") == nil)
            #expect(current.object(forKey: "animateMenuBarIcon") == nil)
            #expect(current.object(forKey: "appIcon") == nil)
            #expect(current.object(forKey: "portalNames") == nil)
        }
    }

    @Test func onlyBundledLaunchWithoutSocketOverrideCanMigrate() async throws {
        try await withDefaults { old, current in
            old.set(true, forKey: "connectOnLaunch")
            let id = migration.newDomain
            await migration.run(in: current, bundleID: "other", bundleURL: app, environment: [:]) {
                true
            }
            await migration.run(
                in: current, bundleID: id, bundleURL: URL(filePath: "/tmp/debug"), environment: [:]
            ) { true }
            for environment in [
                ["TP_SOCKET": ""], ["TP_SOCKET": "/tmp/test.sock"],
                ["XCTestConfigurationFilePath": "test"],
            ] {
                await migration.run(
                    in: current, bundleID: id, bundleURL: app, environment: environment
                ) { true }
            }
            #expect((current.persistentDomain(forName: id) ?? [:]).isEmpty)
            await launch(current)
            #expect(current.bool(forKey: "connectOnLaunch"))
        }
    }
}
