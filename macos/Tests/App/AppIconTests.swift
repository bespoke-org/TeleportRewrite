import AppKit
import Testing

@testable import TeleportMenuBar

@MainActor
struct AppIconTests {
    @Test func artworkMatchesPicker() throws {
        for icon in AppIcon.allCases {
            for appearance in (icon == .ice ? ["Default", "Dark"] : ["Default"]) {
                let thumbnail = artwork.appending(path: "\(icon.rawValue)-\(appearance).png")
                let preview = try #require(NSImage(contentsOf: thumbnail))
                #expect(preview.isValid)
            }
            if icon != .ice {
                let image = try #require(
                    NSImage(contentsOf: artwork.appending(path: "\(icon.rawValue).png")))
                #expect(image.isValid)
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
        let settings = AppIconSettings(app: app, defaults: defaults)
        #expect(settings.selection == .ice)
        defaults.set("Mango", forKey: "appIcon")
        let missing = AppIconSettings(app: app, defaults: defaults)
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
        let existing = AppIconSettings(app: app, defaults: defaults)
        #expect(existing.selection == .berry)
        #expect(existing.change == nil)

        #expect(NSWorkspace.shared.setIcon(nil, forFile: app.path, options: []))
        let update = AppIconSettings(app: app, defaults: defaults)
        #expect(update.change != nil)
        await update.change?.value
        #expect(update.selection == .berry)
        update.select(.ice)
        await update.change?.value
        #expect(!update.changeFailed)
        #expect(defaults.string(forKey: "appIcon") == "Ice")
        #expect(!files.fileExists(atPath: app.appending(path: "Icon\r").path))
    }

    private var artwork: URL {
        URL(filePath: #filePath).deletingLastPathComponent()
            .appending(path: "../../Resources/Icons").standardizedFileURL
    }
}
