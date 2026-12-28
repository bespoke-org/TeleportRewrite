import ServiceManagement
import SwiftUI

enum SettingsPage: String, CaseIterable {
    case general, portals, routing, about

    var label: (title: String, icon: NSImage?) {
        func symbol(_ name: String) -> NSImage? {
            NSImage(systemSymbolName: name, accessibilityDescription: nil)?
                .withSymbolConfiguration(.init(pointSize: 14, weight: .medium, scale: .medium))
        }

        return switch self {
        case .general: ("General", symbol("gearshape"))
        case .portals: ("Portals", MenuBarIcon.portals)
        case .routing: ("Routing", symbol("arrow.triangle.branch"))
        case .about: ("About", symbol("info.circle"))
        }
    }
}

struct SettingsView: View {
    let model: ConnectionModel
    @AppStorage("settingsPage") private var page = SettingsPage.general
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    @State private var commandLineTool = CommandLineTool()
    @State private var contentHeight: CGFloat = 0

    var body: some View {
        ZStack(alignment: .top) {
            GeneralSettings(model: model)
                .settingsPane(selected: page == .general)
            VStack(spacing: 0) {
                if let migration = model.migration, migration.available {
                    VStack(spacing: 8) {
                        if migration.hasSnapshot {
                            Button("Import from Original Teleport…") { migration.start(model) }
                        }
                        if migration.hasHelper {
                            Button("Remove Old Network Helper…") {
                                migration.start(model, helperOnly: true)
                            }
                        }
                    }
                    .buttonStyle(.glass)
                    .padding(.top, 12)
                    .disabled(model.portals.busy)
                }
                PortalsSettings(store: model.portals, selected: page == .portals)
            }
            // A fast tab switch can beat the first load. Avoid resizing to the spinner.
            .frame(minHeight: model.portals.list == nil ? contentHeight : nil)
            .settingsPane(selected: page == .portals)
            RoutingSettings(
                store: model.portals, selected: page == .routing,
                connection: model.status.snapshot
            )
            .settingsPane(selected: page == .routing)
            AboutSettings(tool: commandLineTool)
                .settingsPane(selected: page == .about)
        }
        .onChange(of: page == .general, initial: true) { _, selected in
            // Portals can open while General is still loading the kill switch capability.
            if selected && model.portals.list == nil {
                Task { [portals = model.portals] in await portals.load() }
            }
        }
        .onChange(of: page == .general && scenePhase == .active, initial: true) { _, active in
            guard active else { return }
            model.services.refreshLoginItem()
        }
        .onChange(of: page == .about && scenePhase == .active, initial: true) { _, active in
            if active { commandLineTool.refresh() }
        }
        .contentShape(Rectangle())
        .gesture(WindowDragGesture())
        .navigationTitle("Teleport")
        .toolbar {
            ToolbarSpacer(.flexible)
            ToolbarItem {
                SettingsPicker(selection: $page)
                    .controlSize(.extraLarge)
                    .fixedSize()
                    .glassEffect(.regular.interactive(false), in: .capsule)
                    .padding(.trailing, 9)  // grid: ok Match AppKit's traffic light inset.
            }
            .sharedBackgroundVisibility(.hidden)
            ToolbarSpacer(.flexible)
        }
        .toolbarBackgroundVisibility(.hidden, for: .windowToolbar)
        .frame(width: 520)
        .fixedSize(horizontal: false, vertical: true)
        .onGeometryChange(for: CGFloat.self) {
            $0.size.height.rounded(.up)
        } action: { height in
            let animate = contentHeight > 0 && !reduceMotion
            withAnimation(animate ? .easeInOut(duration: 0.2) : nil) {
                contentHeight = height
            }
        }
        .modifier(AnimatedWindowHeight(animatableData: contentHeight))
        .containerBackground(.ultraThickMaterial, for: .window)
        .windowResizeAnchor(.top)
        .windowFullScreenBehavior(.disabled)
    }
}

extension View {
    // Keep controls at their natural size between visits. Only the selected pane sizes the window.
    fileprivate func settingsPane(selected: Bool) -> some View {
        fixedSize(horizontal: false, vertical: true)
            .frame(height: selected ? nil : 0, alignment: .bottom)
            .opacity(selected ? 1 : 0)
            .disabled(!selected)
            .allowsHitTesting(selected)
            .accessibilityHidden(!selected)
    }
}

private struct SettingsPicker: NSViewRepresentable {
    @Binding var selection: SettingsPage
    private static let pages = SettingsPage.allCases

    func makeNSView(context: Context) -> TabControl {
        let hairSpace = "\u{200A}"
        let labels = Self.pages.map(\.label)
        let control = TabControl(
            labels: labels.map { hairSpace + $0.title }, trackingMode: .selectOne,
            target: nil, action: #selector(TabControl.selectPage)
        )
        control.target = control
        control.setAccessibilityLabel("Settings")
        #if canImport(AppKit, _version: 2775)  // macOS 27 SDK
            if #available(macOS 27, *) { control.role = .tabs }
        #endif
        for (index, label) in labels.enumerated() {
            control.setImage(label.icon, forSegment: index)
        }
        return control
    }

    func updateNSView(_ control: TabControl, context: Context) {
        control.selection = $selection
        let index = Self.pages.firstIndex(of: selection) ?? -1
        if control.selectedSegment != index { control.selectedSegment = index }
    }

    final class TabControl: NSSegmentedControl {
        var selection: Binding<SettingsPage>?
        private var pendingHoverPoint: NSPoint?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            // SwiftUI Settings keeps the two-row preference toolbar even with the title hidden.
            if window?.toolbarStyle == .preference { window?.toolbarStyle = .unified }
        }

        @objc func selectPage() {
            guard pages.indices.contains(selectedSegment) else { return }
            selection?.wrappedValue = pages[selectedSegment]
        }

        override func performKeyEquivalent(with event: NSEvent) -> Bool {
            guard window?.isKeyWindow == true,
                event.modifierFlags.intersection([.command, .option, .control, .shift]) == .command,
                // Some layouts put the number on the shifted layer of the same key.
                let number = event.charactersIgnoringModifiers?.first?.wholeNumberValue
                    ?? event.characters(byApplyingModifiers: .shift)?.first?.wholeNumberValue,
                (1...pages.count).contains(number)
            else { return super.performKeyEquivalent(with: event) }
            selection?.wrappedValue = pages[number - 1]
            return true
        }

        // AppKit also checks the stationary pointer when rebuilding hover areas
        // during window resizing. That draws a second pill ahead of the sliding one.
        override func addTrackingArea(_ area: NSTrackingArea) {
            if area.owner is NSSegmentedCell, area.options.contains(.mouseEnteredAndExited) {
                pendingHoverPoint = window?.mouseLocationOutsideOfEventStream
                return
            }
            super.addTrackingArea(area)
        }

        override func convert(_ point: NSPoint, from view: NSView?) -> NSPoint {
            if view == nil, point == pendingHoverPoint {
                pendingHoverPoint = nil
                let event = window?.currentEvent
                if event?.type == .mouseEntered || event?.locationInWindow != point {
                    return NSPoint(x: -1, y: -1)
                }
            }
            return super.convert(point, from: view)
        }
    }
}

// A plain animated frame gives the window only the final size. Feed it each intermediate height.
private struct AnimatedWindowHeight: ViewModifier, Animatable {
    var animatableData: CGFloat

    func body(content: Content) -> some View {
        // Match AppKit's whole-point window height to avoid half-point overflow in the form.
        let height = animatableData.rounded()
        content.frame(height: height > 0 ? height : nil, alignment: .top)
    }
}

private struct GeneralSettings: View {
    let model: ConnectionModel
    @AppStorage("connectOnLaunch") private var connectOnLaunch = false
    @AppStorage("animateMenuBarIcon") private var animateMenuBarIcon = true

    var body: some View {
        @Bindable var services = model.services

        Form {
            Section("Connection") {
                @Bindable var connection = model
                Toggle(
                    "Kill Switch",
                    isOn: Binding(
                        get: { model.killSwitch != nil }, set: { model.setKillSwitch($0) })
                )
                .disabled(!model.canChangeProtection)
                .alert(
                    "Couldn’t confirm the kill switch setting",
                    isPresented: $connection.protectionError
                ) {
                    Button("OK") {}
                } message: {
                    Text("Check the connection and try again.")
                }
            }

            Section("Appearance") {
                Toggle("Animate menu bar icon", isOn: $animateMenuBarIcon)
                AppIconPicker()
            }

            Section("Startup") {
                Toggle(
                    "Launch at login",
                    isOn: Binding(
                        get: { services.launchAtLogin },
                        // A direct method reference crashes the Xcode 26 compiler.
                        set: { services.setLaunchAtLogin($0) }
                    )
                )
                Toggle("Connect on launch", isOn: $connectOnLaunch)
                    .onChange(of: connectOnLaunch) {
                        if !connectOnLaunch { model.cancelLaunchConnection() }
                    }
            }
        }
        .formStyle(.grouped)
        .toggleStyle(.switch)
        .scrollContentBackground(.hidden)
        .frame(maxHeight: 620)
        .scrollBounceBehavior(.basedOnSize)
        .alert("Couldn’t change “Launch at login”", isPresented: $services.loginItemChangeFailed) {
            Button("Open Login Items", action: SMAppService.openSystemSettingsLoginItems)
            Button("Cancel", role: .cancel) {}
        } message: {
            if services.launchAtLogin {
                Text("Teleport will still open when you log in.")
            } else {
                Text("Teleport won’t open automatically when you log in.")
            }
        }
    }
}
