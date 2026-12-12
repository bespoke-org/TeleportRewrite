import AppKit
import DaemonClient
import SwiftUI

struct DestinationPicker: View {
    let model: ConnectionModel
    let rowHeight: CGFloat

    private var selectedID: String? {
        model.catalog.list?.selectedID(for: model.status, pendingChange: model.pendingChange)
    }

    private var isEnabled: Bool {
        guard model.pendingChange == nil, case .loaded(let list) = model.catalog,
            !list.nodes.isEmpty
        else { return false }
        return model.status.stage == .disconnected || model.status.isVPNConnected
    }

    private var title: String {
        switch model.catalog {
        case .loading(nil): return "Loading destinations…"
        case .unavailable: return "Destinations"
        case .failed(nil): return "Couldn’t load destinations"
        case .loaded(let list), .loading(let list?), .failed(let list?):
            guard !list.nodes.isEmpty else { return "No destinations" }
            guard let selectedID else { return "Destinations" }
            return list.nodes.first(where: { $0.id == selectedID })?.name
                ?? "Destination unavailable"
        }
    }

    var body: some View {
        HStack {
            Text(verbatim: title)
                .lineLimit(1)
            Spacer()
            if model.pendingChange != nil || model.status.stage == .connecting
                || model.status.stage == .disconnecting
            {
                ProgressView().controlSize(.mini)
            } else if isEnabled {
                Image(systemName: "chevron.down")
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.horizontal, 8)
        .frame(height: rowHeight)
        .accessibilityHidden(true)
        .overlay {
            NativePicker(
                destinations: model.catalog.list?.nodes ?? [], selectedID: selectedID, title: title,
                choose: model.chooseDestination)
        }
        .modifier(
            MenuRowHighlight(
                shape: .rect(cornerRadius: 6),
                foreground: isEnabled ? .primary : .secondary)
        )
        .disabled(!isEnabled)
        .help(title)
    }

    private struct NativePicker: NSViewRepresentable {
        let destinations: [Destination]
        let selectedID: String?
        let title: String

        let choose: (String) -> Void

        final class Coordinator: NSObject {
            var picker: NativePicker?

            @objc func selectDestination(_ sender: NSMenuItem) {
                guard let id = sender.representedObject as? String else { return }
                picker?.choose(id)
            }
        }

        func makeCoordinator() -> Coordinator { Coordinator() }

        func makeNSView(context: Context) -> NSPopUpButton {
            let button = NSPopUpButton(frame: .zero, pullsDown: true)
            button.isBordered = false
            button.isTransparent = true
            if let cell = button.cell as? NSPopUpButtonCell {
                cell.arrowPosition = .noArrow
                cell.altersStateOfSelectedItem = false
            }
            button.setAccessibilityLabel("Destination")
            button.setAccessibilityIdentifier("destinationMenu")
            return button
        }

        func sizeThatFits(_ proposal: ProposedViewSize, nsView: NSPopUpButton, context: Context)
            -> CGSize?
        {
            proposal.replacingUnspecifiedDimensions()
        }

        func updateNSView(_ button: NSPopUpButton, context: Context) {
            if button.isEnabled, !context.environment.isEnabled {
                button.menu?.cancelTrackingWithoutAnimation()
            }
            button.isEnabled = context.environment.isEnabled
            button.setAccessibilityValue(title)

            let previous = context.coordinator.picker
            context.coordinator.picker = self
            let catalogChanged = destinations != (previous?.destinations ?? [])
            if catalogChanged {
                button.menu?.cancelTrackingWithoutAnimation()
                let menu = NSMenu()
                menu.autoenablesItems = false
                // A pull-down button reserves its first item for the closed button's title.
                menu.addItem(NSMenuItem(title: "Destination", action: nil, keyEquivalent: ""))
                for node in destinations {
                    let item = NSMenuItem(
                        title: node.name, action: #selector(Coordinator.selectDestination(_:)),
                        keyEquivalent: "")
                    item.representedObject = node.id
                    item.target = context.coordinator
                    menu.addItem(item)
                }
                button.menu = menu
            }
            if catalogChanged || selectedID != previous?.selectedID {
                for item in button.itemArray.dropFirst() {
                    item.state = (item.representedObject as? String) == selectedID ? .on : .off
                }
            }
        }
    }
}
