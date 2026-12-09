import SwiftUI

struct SettingsView: View {
    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Text("Connection status")
                .font(.headline)
            Text("The menu shows the status reported by the Teleport daemon. Use tp-cli to manage the connection.")
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(24)
        .frame(width: 360, alignment: .leading)
    }
}
