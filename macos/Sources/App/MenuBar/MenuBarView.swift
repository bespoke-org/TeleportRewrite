import DaemonClient
import ServiceManagement
import SwiftUI

struct MenuBarView: View {
    private static let rowHeight: CGFloat = 24

    let model: ConnectionModel
    private var status: DaemonStatus { model.status }
    @Environment(\.openSettings) private var openSettings
    @Environment(\.dismiss) private var dismiss
    @AppStorage("settingsPage") private var settingsPage = SettingsPage.general
    @Environment(AppUpdates.self) private var updates: AppUpdates?
    @State private var confirmingReset = false

    var body: some View {
        VStack(spacing: 0) {
            header

            Divider()
                .padding(.horizontal, 12)

            if model.protectionWarning {
                protectionNotice
                Divider().padding(.horizontal, 12)
            }
            if model.canRecoverAgent {
                HStack {
                    Button("Check Again", action: model.retryStatus)
                    Button("Reset Connection…") { confirmingReset = true }
                }
                .controlSize(.small)
                .buttonStyle(.glass)
                .padding(.vertical, 6)
            } else if model.catalog.canAddFirstPortal {
                Button {
                    // Settings may not be the main window while its editor is open.
                    if !NSApp.windows.contains(where: { $0.attachedSheet != nil }) {
                        settingsPage = .portals
                    }
                    showSettings()
                } label: {
                    HStack {
                        Text("Add a Portal…")
                        Spacer()
                        Image(systemName: "plus").foregroundStyle(.secondary)
                            .accessibilityHidden(true)
                    }
                    .padding(.horizontal, 12)
                }
                .buttonStyle(.menuRow(height: Self.rowHeight))
                .help("Open Portals in Settings")
                .padding(.vertical, 4)
            } else {
                DestinationPicker(model: model, rowHeight: Self.rowHeight)
                    .padding(.vertical, 4)
            }

            if let message = model.connectionMessage {
                messageRow(
                    message,
                    dismiss: message == model.lastMessage
                        ? { @MainActor in model.dismissMessage() } : nil)
            } else if let notice = model.destinations.notice {
                messageRow(.text(notice)) { model.destinations.notice = nil }
            }

            Divider()
                .padding(.horizontal, 12)

            VStack(spacing: 0) {
                if model.awaitingHelperApproval {
                    Button("Cancel Connection", action: model.cancelHelperApproval)
                        .buttonStyle(.link)
                }
                command("Settings…", key: ",", action: showSettings)
                if let updates, updates.available {
                    Button {
                        dismiss()
                        updates.check()
                    } label: {
                        Text("Check for Updates…")
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 12)
                    }
                    .buttonStyle(.menuRow(height: Self.rowHeight))
                }
                command("Quit Teleport", key: "q") { NSApp.terminate(nil) }
            }
            .padding(.top, 6)
            .padding(.bottom, 4)
        }
        .padding(.horizontal, 4)
        .font(.system(size: 13))
        .frame(width: 280)
        .onAppear {
            model.panelOpened()
            // Opening Settings dismisses this menu. Let the initial read finish across that handoff.
            if model.portals.list == nil {
                Task { [portals = model.portals] in await portals.load() }
            }
        }
        .task { await model.services.refreshHelperStatus() }
        .onDisappear(perform: model.panelClosed)
        .alert("Reset the connection?", isPresented: $confirmingReset) {
            Button("Reset Connection", role: .destructive, action: model.restartAgent)
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("If Teleport is connected, resetting can disconnect it.")
        }
    }

    private var protectionNotice: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(
                model.protectionUnconfirmed
                    ? "Teleport can’t verify whether direct traffic is blocked."
                    : status.isRecoveringVPN
                        ? "The kill switch is blocking direct traffic while Teleport reconnects."
                        : "The kill switch is blocking direct traffic until the VPN connects."
            )
            .fixedSize(horizontal: false, vertical: true)
            if status.isAvailable {
                HStack {
                    if status.stage == .disconnected {
                        Button("Retry Connection", action: model.retryProtectedConnection)
                            .disabled(model.powerAction == nil)
                    }
                    Button("Allow Direct Traffic", action: model.allowDirectTraffic)
                        .disabled(!model.canReleaseProtection)
                }
                .buttonStyle(.glass)
                .buttonBorderShape(.capsule)
                .controlSize(.small)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }

    private var header: some View {
        HStack {
            VStack(alignment: .leading, spacing: 2) {
                Text("Teleport")
                    .font(.system(size: 14, weight: .semibold))
                HStack(spacing: 5) {
                    Circle()
                        .fill(status.isVPNConnected ? .green : .secondary)
                        .frame(width: 7, height: 7)
                        .accessibilityHidden(true)
                    Text(model.statusTitle)
                        .font(.system(size: 12))
                        .foregroundStyle(.secondary)
                }
            }
            Spacer(minLength: 0)
            powerButton
                .accessibilityIdentifier("connectionPower")
                .disabled(model.powerAction == nil)
        }
        .padding(.horizontal, 12)
        .padding(.top, 2)
        .frame(height: 58)
    }

    private func messageRow(_ message: ConnectionMessage, dismiss: (@MainActor () -> Void)?)
        -> some View
    {
        HStack(alignment: .top) {
            messageView(message)
                .buttonStyle(.link)
                .font(.caption)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 4)
            if let dismiss {
                Button("Dismiss Message", systemImage: "xmark.circle.fill", action: dismiss)
                    .labelStyle(.iconOnly)
                    .buttonStyle(.plain)
                    .help("Dismiss this message")
            }
        }
        .padding(.horizontal, 12)
        .padding(.bottom, 6)
    }

    @ViewBuilder private func messageView(_ message: ConnectionMessage) -> some View {
        switch message {
        case .backgroundApproval:
            Button {
                dismiss()
                SMAppService.openSystemSettingsLoginItems()
            } label: {
                Text(verbatim: message.text).multilineTextAlignment(.leading)
            }
            .help("Open Login Items & Extensions")
        case .retryAgentSetup:
            Button(message.text, action: model.retryRegistration)
        case .setUpHelper, .retryHelperSetup:
            Button(message.text, action: model.services.setUpHelper)
                .disabled(model.services.isSettingUpHelper)
        default:
            Text(verbatim: message.text)
        }
    }

    private var powerButton: some View {
        let label: String
        let help: String
        let cancelling = model.canCancelConnection
        switch model.powerAction {
        case .disconnect:
            if model.protectionWarning {
                label = "Allow Direct Traffic"
                help = "Cancel the connection attempt and allow direct traffic"
            } else {
                label = cancelling ? "Cancel Connection" : "Disconnect"
                help =
                    cancelling
                    ? "Cancel the connection attempt" : "Disconnect from this destination"
            }
        case .connect:
            label = "Connect"
            help = "Connect to the selected destination"
        default:
            label = model.statusTitle
            help =
                status.stage == .disconnecting
                ? "Restoring your network settings" : model.statusTitle
        }
        return Button(action: model.toggleConnection) {
            Label(label, systemImage: "power")
                .labelStyle(.iconOnly)
                .imageScale(.large)
                .foregroundStyle(
                    status.isVPNConnected ? Color.green : Color(nsColor: .secondaryLabelColor)
                )
        }
        .buttonStyle(.glass)
        .buttonBorderShape(.circle)
        .controlSize(.large)
        .help(help)
    }

    private func showSettings() {
        dismiss()
        openSettings()
        NSApp.activate()
    }

    private func command(
        _ title: LocalizedStringKey, key: KeyEquivalent, action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            HStack {
                Text(title)
                Spacer()
                Text(verbatim: "⌘ \(key.character.uppercased())")
                    .foregroundStyle(.secondary)
                    .accessibilityHidden(true)
            }
            .padding(.horizontal, 12)
        }
        .buttonStyle(.menuRow(height: Self.rowHeight))
        .keyboardShortcut(key, modifiers: .command)
    }
}

extension ButtonStyle where Self == MenuRowButtonStyle {
    static func menuRow(height: CGFloat, foreground: Color = .primary, active: Bool = false) -> Self
    {
        Self(height: height, foreground: foreground, active: active)
    }
}

struct MenuRowButtonStyle: ButtonStyle {
    let height: CGFloat
    let foreground: Color
    let active: Bool

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .frame(height: height)
            .modifier(
                MenuRowHighlight(
                    isPressed: configuration.isPressed || active, foreground: foreground))
    }
}
