import DaemonClient
import SwiftUI

struct PopoverView: View {
    private static let rowHeight: CGFloat = 24

    @ObservedObject var monitor: ConnectionMonitor
    private var status: DaemonStatus { monitor.status }
    @Environment(\.openSettings) private var openSettings
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Teleport")
                        .font(.system(size: 14, weight: .semibold))
                    HStack(spacing: 5) {
                        Circle()
                            .fill(status.isConnected ? .green : .secondary)
                            .frame(width: 7, height: 7)
                            .accessibilityHidden(true)
                        Text(status.title)
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                    }
                }
                .help(status.detail)
                Spacer(minLength: 0)
                Button("Connection control", systemImage: "power") {}
                .labelStyle(.iconOnly)
                .font(.system(size: 17, weight: .medium))
                .buttonStyle(PopoverButtonStyle(
                    shape: .circle, width: 32, height: 32,
                    foreground: status.isConnected ? .green : .secondary
                ))
                .accessibilityIdentifier("connectionPower")
                .disabled(true)
                .help("Connection controls are read-only.")
            }
            .padding(.horizontal, 8)
            .padding(.top, 2)
            .frame(height: 58)

            Divider()
                .padding(.horizontal, 8)

            DestinationPicker(catalog: monitor.catalog, connectedNodeID: status.connectedNodeID, rowHeight: Self.rowHeight)
                .padding(.vertical, 4)

            Divider()
                .padding(.horizontal, 8)

            VStack(spacing: 0) {
                command("Settings…", key: ",", action: showSettings)
                command("Quit Teleport", key: "q") { NSApp.terminate(nil) }
            }
            .padding(.top, 6)
            .padding(.bottom, 8)
        }
        .padding(.horizontal, 8)
        .font(.system(size: 13))
        .frame(width: 280)
        .onAppear(perform: monitor.panelOpened)
        .onDisappear(perform: monitor.panelClosed)
    }

    private func showSettings() {
        dismiss()
        openSettings()
        NSApp.activate()
    }

    private func command(_ title: LocalizedStringKey, key: KeyEquivalent, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack {
                Text(title)
                Spacer()
                Text(verbatim: "⌘ \(key.character.uppercased())")
                    .foregroundStyle(.secondary)
                    .accessibilityHidden(true)
            }
            .padding(.horizontal, 8)
        }
        .buttonStyle(PopoverButtonStyle(shape: .rect(cornerRadius: 6), height: Self.rowHeight))
        .keyboardShortcut(key, modifiers: .command)
    }
}

private struct PopoverButtonStyle<S: Shape>: ButtonStyle {
    let shape: S
    var width: CGFloat?
    let height: CGFloat
    var foreground: Color = .primary

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .frame(width: width, height: height)
            .modifier(MenuRowHighlight(shape: shape, isPressed: configuration.isPressed, foreground: foreground))
    }
}

private extension DaemonStatus {
    var title: LocalizedStringKey {
        switch self {
        case .checking: "Checking status…"
        case .unavailable: "Daemon unavailable"
        case .reported(let snapshot):
            switch snapshot.stage {
            case .disconnected: "Disconnected"
            case .connecting: "Connecting…"
            case .connected: "Connected"
            case .disconnecting: "Disconnecting…"
            }
        }
    }

    var detail: String {
        if case .reported(let snapshot) = self, let error = snapshot.lastError { return error }
        return ""
    }
}
