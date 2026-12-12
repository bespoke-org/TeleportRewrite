import ServiceManagement
import SwiftUI

struct SettingsView: View {
    let model: ConnectionModel
    private var services: BackgroundServices { model.services }
    @Environment(\.scenePhase) private var scenePhase
    @State private var confirmingReset = false

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 8) {
                Text("Connection").font(.headline)
                connectionSettings
                if model.helperUpdateRequired {
                    Text(
                        """
                        Teleport’s network helper is running a different version. \
                        Restart your Mac, then open Teleport and connect again.
                        """
                    )
                    .font(.callout)
                }
            }
            if services.hasManagedHelper {
                Divider()
                VStack(alignment: .leading, spacing: 8) {
                    Text("Permissions").font(.headline)
                    permissionSettings
                }
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .padding(24)
        .frame(width: 360, alignment: .leading)
        .task(id: scenePhase) { await services.refreshHelperStatus() }
        .alert("Reset the connection?", isPresented: $confirmingReset) {
            Button("Reset Connection", role: .destructive, action: model.restartAgent)
            Button("Cancel", role: .cancel) {}
        } message: {
            Text("If Teleport is connected, resetting can disconnect it.")
        }
    }

    @ViewBuilder private var connectionSettings: some View {
        if services.agentState == .requiresApproval {
            approveBackgroundActivity
        } else {
            Text(model.statusTitle)
            if case .failed = services.agentState, services.canRetryRegistration {
                Button("Try Again", action: model.retryRegistration)
            } else if model.canRecoverAgent {
                HStack {
                    Button("Check Again", action: model.retryStatus)
                    Button("Reset Connection…") { confirmingReset = true }
                }
            }
        }
    }

    @ViewBuilder private var permissionSettings: some View {
        switch services.helperState {
        case .enabled:
            Text("Teleport can manage your Mac’s network settings.")
        case .requiresApproval:
            if services.agentState != .requiresApproval { approveBackgroundActivity }
            Text("macOS may ask for an administrator’s password.")
        case .failed:
            Text("Teleport couldn’t finish setting up your connection.")
            Button("Try Again", action: services.setUpHelper)
                .disabled(services.isSettingUpHelper)
        case nil:
            Text("Allow Teleport to manage your Mac’s network settings when you connect.")
            Button(
                services.isSettingUpHelper ? "Setting Up…" : "Set Up Connection…",
                action: services.setUpHelper
            )
            .disabled(services.isSettingUpHelper)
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
