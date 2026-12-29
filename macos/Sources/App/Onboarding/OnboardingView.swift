import DaemonClient
import SwiftUI

struct OnboardingView: View {
    static let windowID = "onboarding"
    let model: ConnectionModel
    @Environment(AppIconSettings.self) private var icons
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var flow = SetupFlow()
    @State private var flight = OrbFlight()
    @State private var lastAdd: ContinuousClock.Instant?

    private var title: String {
        switch flow.step {
        case .welcome: "Ready to Teleport?"
        case .link: "Add your first portal"
        case .routing: "Choose routing"
        }
    }

    private var subtitle: String {
        switch flow.step {
        case .welcome:
            if icons.style == .clear || icons.style == .tinted {
                return "Choose a color for when macOS uses regular icons."
            }
            return "Choose your app icon. You can change it later in Settings."
        case .link: return "Add Portal saves the link unencrypted on this Mac."
        case .routing:
            if let rule = flow.preset.rule { return "geosite:\(rule.target) → Direct" }
            return "Choose which sites connect directly when you use a portal."
        }
    }

    private var primary: String {
        switch flow.step {
        case .welcome: "Continue"
        case .link: "Add Portal"
        case .routing: "Teleport"
        }
    }

    var body: some View {
        @Bindable var icons = icons
        VStack(spacing: 0) {
            VStack(spacing: 4) {
                OnboardingOrb(flight: flight, icon: icons.selection)
                Text(title).font(.largeTitle.bold()).contentTransition(.opacity)
                Text(subtitle).foregroundStyle(.secondary).contentTransition(.opacity)
            }.padding(.top, 4)

            ZStack {
                // The icon row sets the same intrinsic height for all three steps.
                Form { Section { AppIconColors() } }
                    .fixedSize(horizontal: false, vertical: true)
                    .opacity(flow.step == .welcome ? 1 : 0)
                    .allowsHitTesting(flow.step == .welcome)
                    .accessibilityHidden(flow.step != .welcome)
                    .disabled(flow.step != .welcome)
                if flow.step == .routing {
                    routing.transition(.opacity)
                } else if flow.step == .link {
                    VStack(spacing: 0) {
                        Form { Section { portalField } }
                            .fixedSize(horizontal: false, vertical: true)
                        Text(
                            "Teleport downloads subscriptions and may test servers while disconnected."
                        )
                        .font(.callout)
                        .foregroundStyle(.secondary)
                    }
                    .transition(.opacity)
                }
            }
            .formStyle(.grouped)
            .scrollContentBackground(.hidden)
            .fixedSize(horizontal: false, vertical: true)
            actions
        }
        .disabled(flow.busy)
        .windowDismissBehavior(flow.busy ? .disabled : .enabled)
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.18), value: flow.step)
        .frame(width: 520)
        .fixedSize(horizontal: false, vertical: true)
        .contentShape(Rectangle())
        .gesture(WindowDragGesture())
        .toolbarBackgroundVisibility(.hidden, for: .windowToolbar)
        .containerBackground(.ultraThickMaterial, for: .window)
        .windowResizeAnchor(.top)
        .windowFullScreenBehavior(.disabled)
        .onAppear { model.cancelLaunchConnection() }
        .task {
            // Launch Services opens a menu extra behind Finder.
            guard let window = flight.origin.window else { return }
            window.orderFrontRegardless()
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.willCloseNotification)) {
            note in
            guard let window = note.object as? NSWindow, window === flight.origin.window else {
                return
            }
            flow.link = ""
            if !flow.busy {
                flight.fly(icon: icons.selection, reduced: reduceMotion, closing: true)
            }
        }
        .onDisappear { flow = SetupFlow() }
        .alert(
            "Set Up Teleport",
            isPresented: Binding(
                get: { flow.notice != nil }, set: { if !$0 { flow.notice = nil } })
        ) {
            Button("OK") {}
        } message: {
            Text(verbatim: flow.notice ?? "")
        }
        .alert("Couldn’t change the app icon", isPresented: $icons.changeFailed) {
            Button("OK") {}
        } message: {
            Text("Check that you have permission to change this copy of Teleport.")
        }
    }

    private var actions: some View {
        HStack(spacing: 8) {
            if flow.step == .link {
                Button("Add Later in Settings") { flow.skipLink() }.buttonStyle(.glass)
            }
            Spacer()
            if flow.busy && (model.portals.busy || model.portals.routing.saving) {
                ProgressView().controlSize(.small)
            }
            if flow.step != .welcome {
                Button("Back") { flow.back() }.buttonStyle(.glass)
            }
            Button {
                // A local add can finish between clicks at the same button position.
                if let event = NSApp.currentEvent, event.type == .keyDown && event.isARepeat {
                    return
                }
                if flow.step == .routing, let lastAdd,
                    lastAdd.duration(to: .now) < .seconds(NSEvent.doubleClickInterval)
                {
                    return
                }
                lastAdd = flow.step == .link ? .now : nil
                Task.immediate {
                    await flow.advance(model) {
                        flight.fly(icon: icons.selection, reduced: reduceMotion)
                    }
                }
            } label: {
                Text(primary).contentTransition(.opacity).frame(minWidth: 72)
            }
            .buttonStyle(.glassProminent)
            .keyboardShortcut(.defaultAction)
            .disabled(flow.step == .link && flow.emptyLink)
        }
        .buttonBorderShape(.capsule)
        .controlSize(.large)
        .padding(.horizontal, 20)
        .padding(.bottom, 20)
    }

    private var routing: some View {
        VStack(spacing: 12) {
            GlassSegments("Routing preset", selection: $flow.preset)
                .controlSize(.extraLarge)
                .fixedSize()
                .glassEffect(.regular.interactive(false), in: .capsule)
            Text(
                flow.preset == .none
                    ? "You can change this later in Settings → Routing." : Route.directWarning
            )
            .font(.callout)
            .foregroundStyle(.secondary)
        }
    }

    private var portalField: some View {
        HStack(spacing: 8) {
            Image(systemName: "link").foregroundStyle(.secondary)
            SecureField(
                "Portal link or subscription URL", text: $flow.link,
                prompt: Text("Portal link or subscription URL")
            )
            .labelsHidden()
            .textFieldStyle(.plain)
            Button("Paste", systemImage: "doc.on.clipboard") {
                if let text = NSPasteboard.general.string(forType: .string) {
                    flow.link = text.trimmingCharacters(in: .whitespacesAndNewlines)
                } else {
                    NSSound.beep()
                }
            }
            .labelStyle(.iconOnly)
            .buttonStyle(.borderless)
            .help("Paste from Clipboard")
        }.padding(.vertical, 4)
    }
}
