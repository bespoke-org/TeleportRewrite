import ServiceManagement
import SwiftUI

enum SettingsPage: String, CaseIterable {
    case general, portals, routing

    var label: (title: String, icon: NSImage?) {
        func symbol(_ name: String) -> NSImage? {
            NSImage(systemSymbolName: name, accessibilityDescription: nil)?
                .withSymbolConfiguration(.init(pointSize: 14, weight: .medium, scale: .medium))
        }

        return switch self {
        case .general: ("General", symbol("gearshape"))
        case .portals: ("Portals", MenuBarIcon.portals)
        case .routing: ("Routing", symbol("arrow.triangle.branch"))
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
            GeneralSettings(model: model, tool: commandLineTool)
                .settingsPane(selected: page == .general)
            PortalsSettings(store: model.portals, selected: page == .portals)
                // A fast tab switch can beat the first load. Avoid resizing to the spinner.
                .frame(minHeight: model.portals.list == nil ? contentHeight : nil)
                .settingsPane(selected: page == .portals)
            VStack(spacing: 8) {
                Image(systemName: "point.bottomleft.forward.to.point.topright.scurvepath")
                    .font(.system(size: 44, weight: .light))
                    .foregroundStyle(.primary, .secondary)
                    .accessibilityHidden(true)
                    .padding(.bottom, 8)
                Text("Routing is coming soon")
                    .font(.title2.weight(.semibold))
                Text(
                    "You’ll be able to choose which sites use Teleport and which connect directly."
                )
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 280)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 40)
            .settingsPane(selected: page == .routing)
        }
        .task {
            if page != .portals && model.portals.list == nil {
                await model.portals.load()
            }
        }
        .onChange(of: page == .general && scenePhase == .active, initial: true) { _, active in
            guard active else { return }
            model.services.refreshLoginItem()
            commandLineTool.refresh()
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
    let tool: CommandLineTool
    @State private var toolChangeFailed = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @AppStorage("connectOnLaunch") private var connectOnLaunch = false
    @AppStorage("animateMenuBarIcon") private var animateMenuBarIcon = true

    var body: some View {
        @Bindable var services = model.services

        Form {
            Section {
                Toggle("Animate menu bar icon", isOn: $animateMenuBarIcon)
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
                @Bindable var connection = model
                Toggle(
                    isOn: Binding(
                        get: { model.killSwitch != nil }, set: { model.setKillSwitch($0) })
                ) {
                    Text("Kill Switch (Experimental)")
                    Text(
                        model.protectionWarning
                            ? "Choose Allow Direct Traffic in the menu before changing this setting."
                            : model.status.stage != .disconnected
                                ? "Disconnect to change this setting."
                                : "Block direct internet access if the VPN drops or switches portals."
                    )
                }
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

            Section("App Icon") {
                AppIconPicker()
            }

            Section("Command Line") {
                HStack {
                    Text("Use `tp` in Terminal")
                    Spacer()
                    Button(action: changeTool) {
                        Text(tool.status == .installed ? "Uninstall" : "Install")
                            .contentTransition(.opacity)
                    }
                    .buttonStyle(.glass)
                    .buttonBorderShape(.capsule)
                    .animation(
                        reduceMotion ? nil : .smooth(duration: 0.22),
                        value: tool.status == .installed
                    )
                    // Keep the glass capsule inside the form’s existing vertical insets.
                    .padding(.vertical, -4)
                    .disabled(tool.busy || (tool.status != .available && tool.status != .installed))
                }
                .help(toolHelp)
                .alert("Couldn’t change the command line tool", isPresented: $toolChangeFailed) {
                    Button("OK") {}
                } message: {
                    Text("Check permissions and whether another tool uses `/usr/local/bin/tp`.")
                }
            }
        }
        .formStyle(.grouped)
        .toggleStyle(.switch)
        .scrollContentBackground(.hidden)
        .frame(maxHeight: 510)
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

    private var toolHelp: LocalizedStringKey {
        switch tool.status {
        case .available: "Install the tp command at /usr/local/bin/tp."
        case .installed: "Installed at /usr/local/bin/tp."
        case .conflict: "Another item already uses /usr/local/bin/tp."
        case .outsideApplications: "Open Teleport from Applications to install tp."
        case .missing: "This copy of Teleport doesn’t include tp."
        }
    }

    private func changeTool() {
        let install = tool.status == .available
        Task {
            do {
                try await tool.setInstalled(install)
            } catch is CancellationError {
                return
            } catch {
                toolChangeFailed = true
            }
        }
    }
}
