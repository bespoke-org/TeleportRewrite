import AppKit
import Testing

@testable import TeleportMenuBar

// Concurrent NSWorkspace icon writes can fail even on different temporary bundles.
@Suite(.serialized)
@MainActor
struct AppIconTests {
    @Test func artworkMatchesPicker() throws {
        for icon in AppIcon.allCases {
            for appearance in ["Default", "Dark"] {
                let thumbnail = artwork.appending(path: "\(icon.rawValue)-\(appearance).png")
                let preview = try #require(NSImage(contentsOf: thumbnail))
                #expect(preview.isValid)
            }
            if icon != .ice {
                for folder in [artwork, artwork.appending(path: "Dark")] {
                    let image = try #require(
                        NSImage(contentsOf: folder.appending(path: "\(icon.rawValue).png")))
                    #expect(image.isValid)
                }
            }
        }
    }

    @Test func customizeReplaceAndReset() async throws {
        let files = FileManager.default
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        let app = files.temporaryDirectory.appending(path: "\(suite).app")
        defer {
            defaults.removePersistentDomain(forName: suite)
            try? files.removeItem(at: app)
        }
        let icons = app.appending(path: "Contents/Resources/Icons")
        try files.createDirectory(at: icons, withIntermediateDirectories: true)
        try files.copyItem(
            at: artwork.appending(path: "Berry.png"), to: icons.appending(path: "Berry.png"))

        defaults.set("Unknown", forKey: "appIcon")
        let settings = AppIconSettings(app: app, defaults: defaults, dark: false)
        #expect(settings.selection == .ice)
        defaults.set("Mango", forKey: "appIcon")
        let missing = AppIconSettings(app: app, defaults: defaults, dark: false)
        await missing.change?.value
        #expect(missing.changeFailed)
        #expect(missing.selection == .ice)
        #expect(defaults.string(forKey: "appIcon") == "Ice")

        settings.select(.lime)
        settings.select(.berry)
        await settings.change?.value
        #expect(!settings.changeFailed)
        #expect(settings.selection == .berry)
        #expect(defaults.string(forKey: "appIcon") == "Berry")

        // A missing image must leave the previous Finder icon and preference intact.
        settings.select(.mango)
        await settings.change?.value
        #expect(settings.changeFailed)
        #expect(settings.selection == .berry)
        #expect(defaults.string(forKey: "appIcon") == "Berry")
        let existing = AppIconSettings(app: app, defaults: defaults, dark: false)
        #expect(existing.selection == .berry)
        #expect(existing.change == nil)

        #expect(NSWorkspace.shared.setIcon(nil, forFile: app.path, options: []))
        let update = AppIconSettings(app: app, defaults: defaults, dark: false)
        #expect(update.change != nil)
        await update.change?.value
        #expect(update.selection == .berry)
        update.select(.ice)
        await update.change?.value
        #expect(!update.changeFailed)
        #expect(defaults.string(forKey: "appIcon") == "Ice")
        #expect(!files.fileExists(atPath: app.appending(path: "Icon\r").path))
    }

    @Test func followsAppearanceUntilFinderOverridesTheIcon() async throws {
        let files = FileManager.default
        let suite = UUID().uuidString
        let defaults = try #require(UserDefaults(suiteName: suite))
        let app = files.temporaryDirectory.appending(path: "\(suite).app")
        defer {
            defaults.removePersistentDomain(forName: suite)
            try? files.removeItem(at: app)
        }
        let resources = app.appending(path: "Contents/Resources")
        try files.createDirectory(at: resources, withIntermediateDirectories: true)
        try files.copyItem(at: artwork, to: resources.appending(path: "Icons"))

        let settings = AppIconSettings(app: app, defaults: defaults, dark: false)
        settings.setDark(true)
        #expect(settings.change == nil)
        // With the light file absent, this only succeeds if the dark artwork is used.
        let light = resources.appending(path: "Icons/Lavender.png")
        try files.removeItem(at: light)
        settings.select(.lavender)
        await settings.change?.value
        #expect(defaults.bool(forKey: "appIconDark"))
        try files.copyItem(at: artwork.appending(path: "Lavender.png"), to: light)
        settings.setDark(false)
        await settings.change?.value
        #expect(!defaults.bool(forKey: "appIconDark"))
        #expect(settings.selection == .lavender)

        // The system can switch appearances between launches.
        let relaunched = AppIconSettings(app: app, defaults: defaults, dark: true)
        await relaunched.change?.value
        #expect(defaults.bool(forKey: "appIconDark"))
        relaunched.setDark(false)
        relaunched.select(.mango)
        relaunched.setDark(true)
        relaunched.select(.berry)
        await relaunched.change?.value
        #expect(!relaunched.changeFailed)
        #expect(defaults.string(forKey: "appIcon") == "Berry")
        #expect(defaults.bool(forKey: "appIconDark"))

        let manual = try #require(NSImage(contentsOf: artwork.appending(path: "Lime.png")))
        #expect(NSWorkspace.shared.setIcon(manual, forFile: app.path, options: []))
        relaunched.setDark(false)
        #expect(relaunched.change == nil)
        let reopened = AppIconSettings(app: app, defaults: defaults, dark: false)
        #expect(reopened.change == nil)
    }

    private var artwork: URL {
        URL(filePath: #filePath).deletingLastPathComponent()
            .appending(path: "../../Resources/Icons").standardizedFileURL
    }
}
