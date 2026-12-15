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
            for folder in [artwork, artwork.appending(path: "Dark")] {
                let image = try #require(
                    NSImage(contentsOf: folder.appending(path: "\(icon.rawValue).png")))
                #expect(image.isValid)
            }
        }
    }

    @Test func switcherGetsFullResolutionArtwork() async throws {
        try await withTemporaryApp { app, _ in
            for dark in [false, true] {
                let icon = FinderIcon.custom(.lime, dark: dark)
                let image = await icon.apply(to: app)
                let source = try #require(image)
                #expect(source.size == NSSize(width: 512, height: 512))
                #expect(
                    source.representations.contains {
                        $0.pixelsWide == 1024 && $0.pixelsHigh == 1024
                    })
            }
            // nil makes AppKit restore the launch icon, which could be Lime.
            let image = await FinderIcon.native.apply(to: app)
            let restored = try #require(image)
            #expect(restored.size == NSSize(width: 512, height: 512))
            #expect(!FileManager.default.fileExists(atPath: app.appending(path: "Icon\r").path))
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

        defaults.set("RegularLight", forKey: "AppleIconAppearanceTheme")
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
        try await withTemporaryApp { app, defaults in
            let files = FileManager.default
            let resources = app.appending(path: "Contents/Resources")
            defaults.set("RegularAutomatic", forKey: "AppleIconAppearanceTheme")
            let settings = AppIconSettings(app: app, defaults: defaults, dark: false)
            settings.refreshStyle(dark: true)
            #expect(settings.change == nil)
            // With the light file absent, this only succeeds if the dark artwork is used.
            let light = resources.appending(path: "Icons/Lavender.png")
            try files.removeItem(at: light)
            settings.select(.lavender)
            await settings.change?.value
            #expect(defaults.bool(forKey: "appIconDark"))
            try files.copyItem(at: artwork.appending(path: "Lavender.png"), to: light)
            settings.refreshStyle(dark: false)
            await settings.change?.value
            #expect(!defaults.bool(forKey: "appIconDark"))
            #expect(settings.selection == .lavender)

            // The system can switch appearances between launches.
            let relaunched = AppIconSettings(app: app, defaults: defaults, dark: true)
            await relaunched.change?.value
            #expect(defaults.bool(forKey: "appIconDark"))
            relaunched.refreshStyle(dark: false)
            relaunched.select(.mango)
            relaunched.refreshStyle(dark: true)
            relaunched.select(.berry)
            await relaunched.change?.value
            #expect(!relaunched.changeFailed)
            #expect(defaults.string(forKey: "appIcon") == "Berry")
            #expect(defaults.bool(forKey: "appIconDark"))

            let manual = try #require(NSImage(contentsOf: artwork.appending(path: "Lime.png")))
            #expect(NSWorkspace.shared.setIcon(manual, forFile: app.path, options: []))
            relaunched.refreshStyle(dark: false)
            #expect(relaunched.change == nil)
            let reopened = AppIconSettings(app: app, defaults: defaults, dark: false)
            #expect(reopened.change == nil)
        }
    }

    @Test func resolvesMacIconStylesSeparatelyFromWindowAppearance() {
        for dark in [true, false] {
            #expect(IconStyle(theme: nil, dark: dark) == .light)
            #expect(IconStyle(theme: "Unknown", dark: dark) == .light)
            #expect(IconStyle(theme: "RegularDark", dark: dark) == .dark)
            #expect(IconStyle(theme: "RegularAutomatic", dark: dark) == (dark ? .dark : .light))
            for suffix in ["Light", "Dark", "Automatic"] {
                #expect(IconStyle(theme: "Clear" + suffix, dark: dark) == .clear)
                #expect(IconStyle(theme: "Tinted" + suffix, dark: dark) == .tinted)
            }
        }
    }

    @Test func followsIconStyleAndRestoresColorAfterClearAndTinted() async throws {
        try await withTemporaryApp { app, defaults in
            let files = FileManager.default
            let custom = app.appending(path: "Icon\r")
            defaults.set("RegularLight", forKey: "AppleIconAppearanceTheme")
            var settings = AppIconSettings(app: app, defaults: defaults, dark: true)
            #expect(settings.style == .light)
            settings.select(.berry)
            await settings.change?.value
            #expect(files.fileExists(atPath: custom.path))
            #expect(!defaults.bool(forKey: "appIconDark"))

            // Exercise the preference observer without changing the Mac's global domain.
            @MainActor func switchStyle(_ theme: String, to expected: IconStyle) async throws {
                defaults.set(theme, forKey: "AppleIconAppearanceTheme")
                let deadline = ContinuousClock.now + .seconds(2)
                while settings.style != expected, ContinuousClock.now < deadline {
                    try await Task.sleep(for: .milliseconds(10))
                }
                try #require(settings.style == expected)
                await settings.change?.value
                #expect(!settings.changeFailed)
            }

            try await switchStyle("RegularDark", to: .dark)
            #expect(defaults.bool(forKey: "appIconDark"))
            try await switchStyle("ClearDark", to: .clear)
            #expect(!files.fileExists(atPath: custom.path))
            #expect(defaults.string(forKey: "appIcon") == "Berry")
            // An update can replace a customized bundle while Clear is active.
            defaults.set(1.0, forKey: "appIconModified")
            settings = AppIconSettings(app: app, defaults: defaults, dark: false)
            #expect(settings.selection == .berry)
            #expect(settings.change == nil)
            try await switchStyle("TintedLight", to: .tinted)
            #expect(!files.fileExists(atPath: custom.path))
            try await switchStyle("RegularLight", to: .light)
            #expect(files.fileExists(atPath: custom.path))
            #expect(!defaults.bool(forKey: "appIconDark"))
            #expect(settings.selection == .berry)
        }
    }

    @Test func manualAppearanceIncludesIceAndSurvivesRelaunch() async throws {
        try await withTemporaryApp { app, defaults in
            let files = FileManager.default
            let resources = app.appending(path: "Contents/Resources")
            let custom = app.appending(path: "Icon\r")
            defaults.set("ClearAutomatic", forKey: "AppleIconAppearanceTheme")
            let settings = AppIconSettings(app: app, defaults: defaults, dark: true)
            settings.select(.ice, appearance: .light)
            await settings.change?.value
            #expect(files.fileExists(atPath: custom.path))
            #expect(!defaults.bool(forKey: "appIconDark"))
            settings.select(.mango, appearance: .dark)
            await Task.yield()
            settings.select(.lime, appearance: .auto)
            settings.select(.ice, appearance: .dark)
            await settings.change?.value
            #expect(!settings.changeFailed)
            #expect(defaults.bool(forKey: "appIconDark"))
            let reopened = AppIconSettings(app: app, defaults: defaults, dark: false)
            #expect(reopened.change == nil)
            #expect(reopened.selection == .ice)
            #expect(reopened.appearance == .dark)
            #expect(reopened.style == .dark)
            try files.removeItem(at: resources.appending(path: "Icons/Ice.png"))
            reopened.select(.ice, appearance: .light)
            await reopened.change?.value
            #expect(reopened.changeFailed)
            #expect(reopened.appearance == .dark)
            #expect(defaults.string(forKey: "appIconAppearance") == "Dark")
            reopened.select(.ice, appearance: .auto)
            await reopened.change?.value
            #expect(!files.fileExists(atPath: custom.path))
        }
    }

    private func withTemporaryApp(_ test: @MainActor (URL, UserDefaults) async throws -> Void)
        async throws
    {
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
        try await test(app, defaults)
    }

    private var artwork: URL {
        URL(filePath: #filePath).deletingLastPathComponent()
            .appending(path: "../../Resources/Icons").standardizedFileURL
    }
}
