import SwiftUI

nonisolated enum AppIcon: String, CaseIterable {
    case ice = "Ice"
    case lavender = "Lavender"
    case lime = "Lime"
    case mango = "Mango"
    case berry = "Berry"
    case graphite = "Graphite"
}

enum IconAppearance: String, CaseIterable {
    case auto = "Auto"
    case light = "Light"
    case dark = "Dark"
}

enum IconStyle: Equatable {
    case light, dark, clear, tinted

    init(theme: String?, dark: Bool) {
        switch theme {
        case "RegularDark": self = .dark
        case "RegularAutomatic": self = dark ? .dark : .light
        case "ClearLight", "ClearDark", "ClearAutomatic": self = .clear
        case "TintedLight", "TintedDark", "TintedAutomatic": self = .tinted
        default: self = .light
        }
    }
}

extension UserDefaults {
    // Undocumented. The default icon style has no value, even in Dark Mode.
    @objc(AppleIconAppearanceTheme) fileprivate dynamic var iconAppearanceTheme: String? {
        string(forKey: "AppleIconAppearanceTheme")
    }
}

nonisolated enum FinderIcon: Equatable {
    case native
    case custom(AppIcon, dark: Bool)

    @concurrent
    func apply(to app: URL) async -> sending NSImage? {
        guard app.pathExtension == "app" else { return nil }
        let image: NSImage?
        switch self {
        case .native:
            image = nil
        case .custom(let color, let dark):
            let icons = app.appending(path: "Contents/Resources/Icons")
            let folder = dark ? icons.appending(path: "Dark") : icons
            let file = folder.appending(path: "\(color.rawValue).png")
            guard let source = NSImage(contentsOf: file) else { return nil }
            image = source
        }
        guard NSWorkspace.shared.setIcon(image, forFile: app.path, options: []) else { return nil }
        return Self.runningIcon(for: app, custom: image)
    }

    static func runningIcon(for app: URL, custom: NSImage? = nil) -> NSImage {
        // Resetting NSApp to nil restores the launch icon, possibly a previous color.
        // Resolve the native icon after removing the override, at full Retina size.
        let icon = custom ?? NSWorkspace.shared.icon(forFile: app.path)
        icon.size = NSSize(width: 512, height: 512)
        return icon
    }
}

@Observable
final class AppIconSettings {
    private let app: URL
    private let defaults: UserDefaults
    @ObservationIgnored private var appearanceObservation: NSKeyValueObservation?
    @ObservationIgnored private var themeObservation: NSKeyValueObservation?
    @ObservationIgnored private var frontmostObservation: NSKeyValueObservation?
    @ObservationIgnored private var settingsCheck: Task<Void, Never>?
    private var dark: Bool
    private var theme: String?
    private(set) var selection: AppIcon = .ice
    private(set) var appearance: IconAppearance = .auto
    @ObservationIgnored private(set) var change: Task<Void, Never>?
    var changeFailed = false

    var style: IconStyle {
        switch appearance {
        case .auto: IconStyle(theme: theme, dark: dark)
        case .light: .light
        case .dark: .dark
        }
    }

    private var target: FinderIcon {
        if style == .clear || style == .tinted || (appearance == .auto && selection == .ice) {
            return .native
        }
        return .custom(selection, dark: style == .dark)
    }

    convenience init() {
        let application = NSApplication.shared
        self.init(app: Bundle.main.bundleURL, defaults: .standard, dark: Self.isDark)
        // The Settings window may never open during this session.
        appearanceObservation = application.observe(\.effectiveAppearance) { [weak self] _, _ in
            Task { @MainActor in self?.refreshStyle(dark: Self.isDark) }
        }
        frontmostObservation = NSWorkspace.shared.observe(
            \.frontmostApplication, options: [.initial]
        ) {
            [weak self] _, _ in
            Task { @MainActor in self?.checkSystemSettings() }
        }
    }

    // Global defaults changes can be coalesced until our next app event.
    // Check while the user is in System Settings and once more when they leave.
    private func checkSystemSettings() {
        let active =
            NSWorkspace.shared.frontmostApplication?.bundleIdentifier
            == "com.apple.systempreferences"
        guard active || settingsCheck != nil else { return }
        settingsCheck?.cancel()
        settingsCheck = nil
        refreshStyle()
        guard active else { return }
        settingsCheck = Task { [weak self] in
            while self != nil {
                try? await Task.sleep(for: .seconds(1))
                guard !Task.isCancelled else { return }
                self?.refreshStyle()
            }
        }
    }

    private static var isDark: Bool {
        NSApplication.shared.effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
    }

    init(app: URL, defaults: UserDefaults, dark: Bool) {
        self.app = app
        self.defaults = defaults
        self.dark = dark
        theme = defaults.iconAppearanceTheme
        themeObservation = defaults.observe(\.iconAppearanceTheme, options: [.new]) {
            [weak self] _, _ in
            Task { @MainActor in self?.refreshStyle() }
        }
        guard let name = defaults.string(forKey: "appIcon"), let saved = AppIcon(rawValue: name)
        else { return }
        let mode =
            defaults.string(forKey: "appIconAppearance").flatMap(IconAppearance.init) ?? .auto
        selection = saved
        appearance = mode

        // An update replaces the bundle. Reapply a missing custom icon, but
        // leave a manual Finder replacement alone.
        if let modified = iconModification {
            guard modified == defaults.double(forKey: "appIconModified"),
                target != .custom(saved, dark: defaults.bool(forKey: "appIconDark"))
            else { return }
        } else {
            guard target != .native else {
                defaults.removeObject(forKey: "appIconModified")
                return
            }
            selection = .ice
            appearance = .auto
        }
        select(saved, appearance: mode)
    }

    private var iconModification: Double? {
        let file = app.appending(path: "Icon\r")
        return try? file.resourceValues(forKeys: [.contentModificationDateKey])
            .contentModificationDate?.timeIntervalSince1970
    }

    func refreshStyle(dark active: Bool? = nil) {
        let newTheme = defaults.iconAppearanceTheme
        let newDark = active ?? dark
        guard newTheme != theme || newDark != dark else { return }
        let previous = target
        theme = newTheme
        dark = newDark
        guard change == nil,
            iconModification == defaults.object(forKey: "appIconModified") as? Double
        else { return }
        if previous != target {
            select(selection)
        } else if target == .native, app == Bundle.main.bundleURL {
            // Clear and Tinted can change appearance without changing the Finder override.
            NSApp.applicationIconImage = FinderIcon.runningIcon(for: app)
        }
    }

    func select(_ icon: AppIcon, appearance mode: IconAppearance? = nil) {
        var applied = (color: selection, appearance: appearance)
        selection = icon
        if let mode { appearance = mode }
        guard change == nil else { return }
        change = Task {
            defer { change = nil }
            // Serialize Finder writes and skip intermediate choices during rapid clicks.
            while true {
                let choice = (selection, appearance)
                let artwork = target
                let image = await artwork.apply(to: app)
                if let image {
                    applied = choice
                    // Finder changes don't refresh the running app's Dock tile.
                    if app == Bundle.main.bundleURL {
                        NSApp.applicationIconImage = image
                    }
                    if case .custom(_, let dark) = artwork {
                        defaults.set(dark, forKey: "appIconDark")
                    }
                    defaults.set(iconModification, forKey: "appIconModified")
                }
                defaults.set(applied.color.rawValue, forKey: "appIcon")
                defaults.set(applied.appearance.rawValue, forKey: "appIconAppearance")
                guard choice == (selection, appearance), artwork == target else { continue }
                if image == nil {
                    (selection, appearance) = applied
                    changeFailed = true
                }
                return
            }
        }
    }
}

struct AppIconPicker: View {
    @Environment(AppIconSettings.self) private var settings
    @FocusState private var focus: AppIcon?

    var body: some View {
        @Bindable var settings = settings
        Group {
            if settings.style == .clear || settings.style == .tinted {
                VStack(alignment: .leading, spacing: 3) {
                    Text(
                        settings.style == .clear
                            ? "macOS uses Clear icons" : "macOS uses Tinted icons")
                    Text(
                        "Your \(settings.selection.rawValue) color is saved. Choose Light or Dark to use it now."
                    )
                    .foregroundStyle(.secondary)
                    .font(.callout)
                }
            } else {
                colors
            }
            HStack {
                Text("Icon style")
                Spacer()
                IconStylePicker(settings: settings)
                    .controlSize(.regular)
                    .fixedSize()
                    .padding(.vertical, -2)
            }
            .help("Auto follows Icon & widget style in System Settings → Appearance.")
        }
        .alert("Couldn’t change the app icon", isPresented: $settings.changeFailed) {
            Button("OK") {}
        } message: {
            Text("Check that you have permission to change this copy of Teleport.")
        }
    }

    private var colors: some View {
        HStack(spacing: 0) {
            ForEach(AppIcon.allCases, id: \.self) { icon in
                let selected = settings.selection == icon
                Button {
                    settings.select(icon)
                } label: {
                    VStack(spacing: 4) {
                        preview(icon, selected: selected)
                        Text(icon.rawValue)
                            .font(.system(size: 11, weight: selected ? .semibold : .regular))
                            .foregroundStyle(selected ? .primary : .secondary)
                            .lineLimit(1)
                    }
                    .frame(maxWidth: .infinity)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .focusable(true, interactions: .activate)
                .focused($focus, equals: icon)
                .accessibilityLabel(icon.rawValue)
                .accessibilityAddTraits(selected ? .isSelected : [])
                .help(icon == .ice ? "Ice (default)" : icon.rawValue)
            }
        }
        .padding(.horizontal, -4)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("App icon")
        .onMoveCommand { direction in
            let icons = AppIcon.allCases
            guard let focus, let current = icons.firstIndex(of: focus),
                direction == .left || direction == .right
            else { return }
            let next = current + (direction == .left ? -1 : 1)
            guard icons.indices.contains(next) else { return }
            self.focus = icons[next]
            settings.select(icons[next])
        }
    }

    private func preview(_ icon: AppIcon, selected: Bool) -> some View {
        let appearance = settings.style == .dark ? "Dark" : "Default"
        let url = Bundle.main.url(
            forResource: "\(icon.rawValue)-\(appearance)", withExtension: "png",
            subdirectory: "Icons")
        let image = url.flatMap { NSImage(contentsOf: $0) } ?? NSImage()
        return Image(nsImage: image)
            .resizable()
            .interpolation(.high)
            .frame(width: 48, height: 48)
            .padding(4)
            .overlay {
                if selected {
                    RoundedRectangle(cornerRadius: 16, style: .continuous)
                        .strokeBorder(Color.accentColor, lineWidth: 2)
                }
            }
            .overlay(alignment: .bottomTrailing) {
                if selected {
                    Image(systemName: "checkmark.circle.fill")
                        .font(.system(size: 16, weight: .bold))
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(.white, Color.accentColor)
                        .frame(width: 20, height: 20)
                        .background(.background, in: Circle())
                        .padding([.trailing, .bottom], -4)
                }
            }
    }
}

private struct IconStylePicker: NSViewRepresentable {
    let settings: AppIconSettings

    func makeNSView(context: Context) -> Control {
        let control = Control(
            labels: IconAppearance.allCases.map(\.rawValue), trackingMode: .selectOne,
            target: nil, action: #selector(Control.selectStyle))
        control.target = control
        control.segmentDistribution = .fillEqually
        control.segmentStyle = .texturedRounded
        control.borderShape = .capsule
        control.setAccessibilityLabel("Icon style")
        #if canImport(AppKit, _version: 2775)  // macOS 27 SDK
            if #available(macOS 27, *) { control.role = .tabs }
        #endif
        return control
    }

    func updateNSView(_ control: Control, context: Context) {
        control.settings = settings
        let index = IconAppearance.allCases.firstIndex(of: settings.appearance) ?? -1
        if control.selectedSegment != index { control.selectedSegment = index }
    }

    final class Control: NSSegmentedControl {
        var settings: AppIconSettings?

        @objc func selectStyle() {
            let modes = IconAppearance.allCases
            guard let settings, modes.indices.contains(selectedSegment) else { return }
            let mode = modes[selectedSegment]
            if mode != settings.appearance { settings.select(settings.selection, appearance: mode) }
        }
    }
}
