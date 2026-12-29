import SwiftUI

struct AboutSettings: View {
    private static let repository = URL(string: "https://github.com/bespoke-org/TeleportRewrite")!
    let tool: CommandLineTool
    @Environment(\.openWindow) private var openWindow
    @Environment(AppIconSettings.self) private var icons
    @Environment(AppUpdates.self) private var updates
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var toolChangeFailed = false

    var body: some View {
        @Bindable var updates = updates
        VStack(spacing: 0) {
            VStack(spacing: 4) {
                if let icon = icons.runningIcon ?? NSApplication.shared.applicationIconImage {
                    Image(nsImage: icon)
                        .resizable().interpolation(.high)
                        .frame(width: 112, height: 112)
                        .accessibilityHidden(true)
                }
                Text("Teleport").font(.largeTitle.bold())
                Text("Version \(AppUpdates.version)").foregroundStyle(.secondary)
                updateAction.padding(.top, 12)
            }
            .padding(.top, 12)
            .padding(.bottom, 8)

            Form {
                Section {
                    if updates.availability == .ready {
                        Toggle("Automatically check for updates", isOn: $updates.automatic)
                    }
                    commandLine
                }
            }
            .formStyle(.grouped)
            .toggleStyle(.switch)
            .scrollContentBackground(.hidden)
            .fixedSize(horizontal: false, vertical: true)

            HStack(spacing: 8) {
                Button("Open Setup…") { openWindow(id: OnboardingView.windowID) }
                Link(destination: Self.repository) {
                    Label("GitHub", systemImage: "chevron.left.forwardslash.chevron.right")
                }
                Link(destination: Self.repository.appending(path: "blob/main/THIRD-PARTY.md")) {
                    Label("Licenses", systemImage: "doc.text")
                }
            }
            .buttonStyle(.glass)
            .buttonBorderShape(.capsule)
            .padding(.bottom, 20)
        }
        .frame(maxWidth: .infinity)
    }

    @ViewBuilder private var updateAction: some View {
        switch updates.availability {
        case .ready:
            Button("Check for Updates", action: updates.check)
                .buttonStyle(.glass)
                .buttonBorderShape(.capsule)
        case .manual:
            Text("Manual updates only").foregroundStyle(.secondary)
        case .failed:
            Text("Updater unavailable").foregroundStyle(.secondary)
        }
    }

    private var commandLine: some View {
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
