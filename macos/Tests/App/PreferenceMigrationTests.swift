import Foundation
import Testing

@testable import TeleportMenuBar

@MainActor
struct PreferenceMigrationTests {
    private let migration = PreferenceMigration(
        oldDomain: "LegacyTests.\(UUID())", newDomain: "MenuTests.\(UUID())")
    private let app = URL(filePath: "/tmp/Test.app")

    private func withDefaults(_ test: (UserDefaults, UserDefaults) -> Void) throws {
        let old = try #require(UserDefaults(suiteName: migration.oldDomain))
        let current = try #require(UserDefaults(suiteName: migration.newDomain))
        defer {
            old.removePersistentDomain(forName: migration.oldDomain)
            current.removePersistentDomain(forName: migration.newDomain)
        }
        test(old, current)
    }

    private func launch(_ defaults: UserDefaults) {
        migration.run(in: defaults, bundleID: migration.newDomain, bundleURL: app, environment: [:])
    }

    @Test func copiesOnlyUserSettingsAndLeavesTheOldDomainIntact() throws {
        try withDefaults { old, current in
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
            launch(current)

            settings["didMigrateRewritePreferences"] = true
            let saved = current.persistentDomain(forName: migration.newDomain)
            let original = old.persistentDomain(forName: migration.oldDomain)
            #expect(saved as NSDictionary? == settings as NSDictionary)
            #expect(original as NSDictionary? == legacy as NSDictionary)
        }
    }

    @Test func respectsExistingValuesAndLaterRemovals() throws {
        try withDefaults { old, current in
            old.set(true, forKey: "connectOnLaunch")
            old.set(["west"], forKey: "favouriteDestinationIDs")
            old.set(["node.west": "Work"], forKey: "portalNames")
            current.set(false, forKey: "connectOnLaunch")
            current.set([], forKey: "favouriteDestinationIDs")
            launch(current)

            #expect(current.object(forKey: "connectOnLaunch") as? Bool == false)
            #expect(current.stringArray(forKey: "favouriteDestinationIDs") == [])
            #expect(
                current.dictionary(forKey: "portalNames") as? [String: String] == [
                    "node.west": "Work"
                ])
            current.removeObject(forKey: "portalNames")
            launch(current)
            #expect(current.object(forKey: "portalNames") == nil)
        }
    }

    @Test func firstLaunchWithoutOldPreferencesStillCompletesMigration() throws {
        try withDefaults { old, current in
            launch(current)
            old.set(true, forKey: "connectOnLaunch")
            launch(current)
            #expect(current.object(forKey: "connectOnLaunch") == nil)
        }
    }

    @Test func rejectsMalformedPreferences() throws {
        try withDefaults { old, current in
            old.set("yes", forKey: "connectOnLaunch")
            old.set(1, forKey: "animateMenuBarIcon")
            old.set("invalid", forKey: "appIcon")
            old.set(["node.west": 42], forKey: "portalNames")
            launch(current)
            #expect(current.object(forKey: "connectOnLaunch") == nil)
            #expect(current.object(forKey: "animateMenuBarIcon") == nil)
            #expect(current.object(forKey: "appIcon") == nil)
            #expect(current.object(forKey: "portalNames") == nil)
        }
    }

    @Test func onlyBundledLaunchWithoutSocketOverrideCanMigrate() throws {
        try withDefaults { old, current in
            old.set(true, forKey: "connectOnLaunch")
            let id = migration.newDomain
            migration.run(in: current, bundleID: "other", bundleURL: app, environment: [:])
            migration.run(
                in: current, bundleID: id, bundleURL: URL(filePath: "/tmp/debug"), environment: [:])
            for environment in [
                ["TP_SOCKET": ""], ["TP_SOCKET": "/tmp/test.sock"],
                ["XCTestConfigurationFilePath": "test"],
            ] {
                migration.run(in: current, bundleID: id, bundleURL: app, environment: environment)
            }
            #expect((current.persistentDomain(forName: id) ?? [:]).isEmpty)
            launch(current)
            #expect(current.bool(forKey: "connectOnLaunch"))
        }
    }
}
