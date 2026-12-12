import ServiceManagement
import SwiftUI

enum SettingsPage: String, CaseIterable {
    case general, portals, routing, diagnostics

    var label: (title: String, symbol: String) {
        switch self {
        case .general: ("General", "gearshape")
        case .portals: ("Portals", "circle.circle")
        case .routing: ("Routing", "arrow.triangle.branch")
        case .diagnostics: ("Nerd Shit", "terminal")
        }
    }
}

struct SettingsView: View {
    let model: ConnectionModel
    @AppStorage("settingsPage") private var page = SettingsPage.general
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var contentHeight: CGFloat = 0

    var body: some View {
        VStack(spacing: 0) {
            switch page {
            case .general: GeneralSettings(model: model)
            case .portals, .routing, .diagnostics: Color.clear.frame(height: 280)
            }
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
        .frame(width: 600)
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
        .task(id: scenePhase) { await model.services.refreshHelperStatus() }
    }
}

private struct SettingsPicker: NSViewRepresentable {
    @Binding var selection: SettingsPage
    private static let pages = SettingsPage.allCases

    func makeNSView(context: Context) -> TabControl {
        let hairSpace = "\u{200A}"
        let control = TabControl(
            labels: Self.pages.map { hairSpace + $0.label.title }, trackingMode: .selectOne,
            target: nil, action: #selector(TabControl.selectPage)
        )
        control.target = control
        control.setAccessibilityLabel("Settings")
        #if canImport(AppKit, _version: 2775)  // macOS 27 SDK
            if #available(macOS 27, *) { control.role = .tabs }
        #endif
        let iconSize = NSImage.SymbolConfiguration(pointSize: 14, weight: .medium, scale: .medium)
        for (index, page) in Self.pages.enumerated() {
            let icon = NSImage(systemSymbolName: page.label.symbol, accessibilityDescription: nil)
            control.setImage(icon?.withSymbolConfiguration(iconSize), forSegment: index)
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
        content.frame(height: animatableData > 0 ? animatableData : nil, alignment: .top)
    }
}

private struct GeneralSettings: View {
    let model: ConnectionModel
    private var services: BackgroundServices { model.services }
    @State private var confirmingReset = false
    @State private var formHeight: CGFloat = 216

    var body: some View {
        Form {
            Section("Connection") {
                if services.agentState == .requiresApproval {
                    approveBackgroundActivity
                } else if case .failed = services.agentState, services.canRetryRegistration {
                    LabeledContent("Background service") {
                        Button("Try Again", action: model.retryRegistration)
                    }
                } else if model.canRecoverAgent {
                    LabeledContent("Service unavailable") {
                        Button("Check Again", action: model.retryStatus)
                        Button("Reset Connection…") { confirmingReset = true }
                    }
                } else {
                    LabeledContent(
                        "Background service",
                        value: model.status.isAvailable ? "Running" : model.statusTitle)
                }
                if model.helperUpdateRequired {
                    Text(
                        "Restart your Mac to finish updating the network helper, then open Teleport and connect again."
                    )
                } else if let message = model.connectionMessage, message.destination == nil {
                    Text(message.text).foregroundStyle(.secondary)
                }
            }
            if services.hasManagedHelper {
                Section("Permissions") {
                    permissionSettings
                }
            }
        }
        .formStyle(.grouped)
        .scrollContentBackground(.hidden)
        .buttonStyle(.glass)
        .onScrollGeometryChange(for: CGFloat.self) {
            $0.contentSize.height
        } action: { _, height in
            if height > 0 { formHeight = min(height.rounded(.up), 440) }
        }
        .frame(height: formHeight)
        .scrollBounceBehavior(.basedOnSize)
        .alert("Reset the connection?", isPresented: $confirmingReset) {
            Button("Reset Connection", role: .destructive, action: model.restartAgent)
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("If Teleport is connected, resetting can disconnect it.")
        }
    }

    @ViewBuilder private var permissionSettings: some View {
        switch services.helperState {
        case .enabled:
            LabeledContent("Network helper") {
                Label("Allowed", systemImage: "checkmark.circle.fill")
                    .foregroundStyle(Color.secondary, Color.green)
            }
            LabeledContent("Background activity") {
                Button("Login Items…", action: SMAppService.openSystemSettingsLoginItems)
            }
        case .requiresApproval:
            if services.agentState != .requiresApproval { approveBackgroundActivity }
            Text("macOS may ask for an administrator’s password.")
        case .failed:
            LabeledContent("Network helper setup failed") {
                Button("Try Again", action: services.setUpHelper)
                    .disabled(services.isSettingUpHelper)
            }
        case nil:
            LabeledContent("Allow Teleport to manage network settings") {
                Button(
                    services.isSettingUpHelper ? "Setting Up…" : "Set Up Connection…",
                    action: services.setUpHelper
                )
                .disabled(services.isSettingUpHelper)
            }
        }
    }

    private var approveBackgroundActivity: some View {
        Button(action: SMAppService.openSystemSettingsLoginItems) {
            Text(verbatim: ConnectionMessage.backgroundApproval.text)
                .multilineTextAlignment(.leading)
        }
        .buttonStyle(.link)
    }
}
