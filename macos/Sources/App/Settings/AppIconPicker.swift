import SwiftUI

nonisolated enum AppIcon: String, CaseIterable {
    case ice = "Ice"
    case lavender = "Lavender"
    case lime = "Lime"
    case mango = "Mango"
    case berry = "Berry"
    case graphite = "Graphite"

    @concurrent
    func apply(to app: URL) async -> Bool {
        guard app.pathExtension == "app" else { return false }
        let workspace = NSWorkspace.shared
        if self == .ice {
            return workspace.setIcon(nil, forFile: app.path, options: [])
        }
        let file = app.appending(path: "Contents/Resources/Icons/\(rawValue).png")
        guard let image = NSImage(contentsOf: file) else { return false }
        return workspace.setIcon(image, forFile: app.path, options: [])
    }
}

@Observable
final class AppIconSettings {
    private let app: URL
    private let defaults: UserDefaults
    private(set) var selection: AppIcon = .ice
    @ObservationIgnored private(set) var change: Task<Void, Never>?
    var changeFailed = false

    init(app: URL = Bundle.main.bundleURL, defaults: UserDefaults = .standard) {
        self.app = app
        self.defaults = defaults
        guard let name = defaults.string(forKey: "appIcon"),
            let saved = AppIcon(rawValue: name), saved != .ice
        else { return }

        // Finder stores custom folder icons in a hidden file named "Icon" plus a carriage
        // return. Replacing the bundle during an update leaves the new copy without it.
        if FileManager.default.fileExists(atPath: app.appending(path: "Icon\r").path) {
            selection = saved
        } else {
            select(saved)
        }
    }

    func select(_ icon: AppIcon) {
        // A user may have changed the icon in Finder since the last selection.
        let previous = selection
        selection = icon
        guard change == nil else { return }
        change = Task {
            defer { change = nil }
            var applied = previous
            // Serialize Finder writes and skip intermediate choices during rapid clicks.
            repeat {
                let target = selection
                if await target.apply(to: app) {
                    applied = target
                } else if selection == target {
                    selection = applied
                    changeFailed = true
                }
                defaults.set(applied.rawValue, forKey: "appIcon")
            } while selection != applied
        }
    }
}

struct AppIconPicker: View {
    @Environment(AppIconSettings.self) private var settings
    @Environment(\.colorScheme) private var scheme
    @FocusState private var focus: AppIcon?

    var body: some View {
        @Bindable var settings = settings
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
        .alert("Couldn’t change the app icon", isPresented: $settings.changeFailed) {
            Button("OK") {}
        } message: {
            Text("Check that you have permission to change this copy of Teleport.")
        }
    }

    private func preview(_ icon: AppIcon, selected: Bool) -> some View {
        let appearance = icon == .ice && scheme == .dark ? "Dark" : "Default"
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
