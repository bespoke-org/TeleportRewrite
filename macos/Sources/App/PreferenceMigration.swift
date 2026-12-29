import Foundation

struct PreferenceMigration {
    let oldDomain: String
    let newDomain: String

    // Capture first launch before writing the marker or starting the agent.
    @discardableResult
    func run(
        in defaults: UserDefaults,
        bundleID: String? = Bundle.main.bundleIdentifier,
        bundleURL: URL = Bundle.main.bundleURL,
        environment: [String: String] = ProcessInfo.processInfo.environment,
        servicesRemoved: () async -> Bool
    ) async -> Bool {
        guard bundleID == newDomain, bundleURL.pathExtension == "app",
            environment["TP_SOCKET"] == nil, environment["XCTestConfigurationFilePath"] == nil
        else { return false }

        let marker = "didMigrateRewritePreferences"
        let saved = defaults.persistentDomain(forName: newDomain) ?? [:]
        // The user can still change Connect on Launch in the old app
        // while a new development build is blocked from registering.
        guard saved[marker] == nil, await servicesRemoved() else { return false }
        let old = defaults.persistentDomain(forName: oldDomain) ?? [:]

        func copy(_ key: String, _ value: Any?) {
            if saved[key] == nil, let value { defaults.set(value, forKey: key) }
        }

        // Never turn a string or number into consent to connect on launch.
        for key in ["connectOnLaunch", "animateMenuBarIcon"] {
            if let value = old[key] as? NSNumber, CFGetTypeID(value) == CFBooleanGetTypeID() {
                copy(key, value)
            }
        }
        copy("favouriteDestinationIDs", old["favouriteDestinationIDs"] as? [String])
        copy("portalNames", old["portalNames"] as? [String: String])
        copy("settingsPage", (old["settingsPage"] as? String).flatMap(SettingsPage.init)?.rawValue)
        copy("appIcon", (old["appIcon"] as? String).flatMap(AppIcon.init)?.rawValue)
        copy(
            "appIconAppearance",
            (old["appIconAppearance"] as? String).flatMap(IconAppearance.init)?.rawValue)

        // A later removal is intentional, even if the old domain still has a value.
        defaults.set(true, forKey: marker)
        return saved.isEmpty && old.isEmpty
    }
}
