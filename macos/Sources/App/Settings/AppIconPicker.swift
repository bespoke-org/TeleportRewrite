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
        var image: NSImage?
        if case .custom(let color, let dark) = self {
            let icons = app.appending(path: "Contents/Resources/Icons")
            let folder = dark ? icons.appending(path: "Dark") : icons
            let file = folder.appending(path: "\(color.rawValue).png")
            image = NSImage(contentsOf: file)
            guard image != nil else { return nil }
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
    @ObservationIgnored private var observations: [NSKeyValueObservation] = []
    @ObservationIgnored private var settingsCheck: Task<Void, Never>?
    private var system: (theme: String?, dark: Bool)
    private(set) var selection: AppIcon = .ice
    private(set) var appearance: IconAppearance = .auto
    @ObservationIgnored private(set) var change: Task<Void, Never>?
    private(set) var runningIcon: NSImage? {
        didSet { NSApp.applicationIconImage = runningIcon }
    }
    var changeFailed = false

    var style: IconStyle {
        switch appearance {
        case .auto: IconStyle(theme: system.theme, dark: system.dark)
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
        self.init(app: Bundle.main.bundleURL, defaults: .standard, dark: Self.isDark)
        // The Settings window may never open during this session.
        observations.append(
            NSApplication.shared.observe(\.effectiveAppearance) { [weak self] _, _ in
                Task { @MainActor in self?.refreshStyle(dark: Self.isDark) }
            })
        observations.append(
            NSWorkspace.shared.observe(\.frontmostApplication, options: [.initial]) {
                [weak self] _, _ in
                Task { @MainActor in self?.checkSystemSettings() }
            })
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
        system = (defaults.iconAppearanceTheme, dark)
        observations.append(
            defaults.observe(\.iconAppearanceTheme) { [weak self] _, _ in
                Task { @MainActor in self?.refreshStyle() }
            })
        guard let saved = defaults.string(forKey: "appIcon").flatMap(AppIcon.init) else { return }
        selection = saved
        appearance =
            defaults.string(forKey: "appIconAppearance").flatMap(IconAppearance.init) ?? .auto
        syncWithFinder(onLaunch: true)
    }

    private var iconModification: Double? {
        let file = app.appending(path: "Icon\r")
        return try? file.resourceValues(forKeys: [.contentModificationDateKey])
            .contentModificationDate?.timeIntervalSince1970
    }

    func refreshStyle(dark: Bool? = nil) {
        let current = (defaults.iconAppearanceTheme, dark ?? system.dark)
        guard current != system else { return }
        system = current
        syncWithFinder()
    }

    private func syncWithFinder(onLaunch: Bool = false) {
        guard change == nil else { return }
        let modified = iconModification
        // Updates replace the bundle. Otherwise respect manual Finder changes.
        let freshBundle = onLaunch && modified == nil
        guard freshBundle || modified == defaults.object(forKey: "appIconModified") as? Double
        else { return }
        let installed: FinderIcon =
            modified == nil
            ? .native : .custom(selection, dark: defaults.bool(forKey: "appIconDark"))
        if installed != target {
            apply(previous: freshBundle ? (.ice, .auto) : (selection, appearance))
        } else if freshBundle {
            defaults.removeObject(forKey: "appIconModified")
        } else if installed == .native, app == Bundle.main.bundleURL {
            // Clear and Tinted can change appearance without changing the Finder override.
            runningIcon = FinderIcon.runningIcon(for: app)
        }
    }

    func select(_ icon: AppIcon, appearance mode: IconAppearance? = nil) {
        let previous = (selection, appearance)
        selection = icon
        if let mode { appearance = mode }
        apply(previous: previous)
    }

    private func apply(previous: (color: AppIcon, appearance: IconAppearance)) {
        guard change == nil else { return }
        change = Task {
            var applied = previous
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
                        runningIcon = image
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
                AppIconColors()
            }
            HStack {
                Text("Icon style")
                Spacer()
                GlassSegments(
                    "Icon style",
                    selection: Binding(
                        get: { settings.appearance },
                        set: { settings.select(settings.selection, appearance: $0) })
                )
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
}

struct AppIconColors: View {
    @Environment(AppIconSettings.self) private var settings
    @FocusState private var focus: AppIcon?

    var body: some View {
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

struct GlassSegments: NSViewRepresentable {
    let labels: [String]
    let label: String
    @Binding var selection: Int

    init<Value>(_ label: String, selection: Binding<Value>)
    where Value: CaseIterable & RawRepresentable & Equatable, Value.RawValue == String {
        let values = Array(Value.allCases)
        self.label = label
        labels = values.map(\.rawValue)
        _selection = Binding(
            get: { values.firstIndex(of: selection.wrappedValue) ?? -1 },
            set: { if values.indices.contains($0) { selection.wrappedValue = values[$0] } })
    }

    func makeNSView(context: Context) -> Control {
        let control = Control(
            labels: labels, trackingMode: .selectOne,
            target: nil, action: #selector(Control.choose))
        control.target = control
        control.segmentDistribution = .fillEqually
        control.segmentStyle = .texturedRounded
        control.borderShape = .capsule
        control.setAccessibilityLabel(label)
        #if canImport(AppKit, _version: 2775)  // macOS 27 SDK
            if #available(macOS 27, *) { control.role = .tabs }
        #endif
        // Lay out the glass segments before AppKit can animate their labels from zero width.
        control.selectedSegment = selection
        control.sizeToFit()
        control.layoutSubtreeIfNeeded()
        return control
    }

    func updateNSView(_ control: Control, context: Context) {
        control.isEnabled = context.environment.isEnabled
        control.selection = $selection
        if control.selectedSegment != selection { control.selectedSegment = selection }
    }

    final class Control: NSSegmentedControl {
        var selection: Binding<Int>?

        @objc func choose() {
            guard (0..<segmentCount).contains(selectedSegment),
                selection?.wrappedValue != selectedSegment
            else { return }
            selection?.wrappedValue = selectedSegment
        }
    }
}
