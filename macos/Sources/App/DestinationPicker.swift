import AppKit
import DaemonClient
import SwiftUI

struct DestinationPicker: View {
    let catalog: DestinationCatalog
    let connectedNodeID: String?
    let rowHeight: CGFloat

    private var destinations: [Destination] {
        if case .loaded(let nodes) = catalog { return nodes }
        return []
    }

    private var title: String {
        switch catalog {
        case .loading: return "Loading destinations…"
        case .unavailable: return "Destinations unavailable"
        case .failed: return "Couldn’t load destinations"
        case .loaded(let nodes):
            guard !nodes.isEmpty else { return "No destinations" }
            guard let connectedNodeID else { return "Destinations" }
            return nodes.first { $0.id == connectedNodeID }?.name ?? "Active destination unavailable"
        }
    }

    var body: some View {
        HStack {
            Text(verbatim: title)
                .lineLimit(1)
            Spacer()
            Image(systemName: "chevron.down")
                .font(.system(size: 10, weight: .semibold))
                .foregroundStyle(.secondary)
        }
        .padding(.horizontal, 8)
        .frame(height: rowHeight)
        .accessibilityHidden(true)
        .overlay {
            NativePicker(destinations: destinations, connectedNodeID: connectedNodeID, title: title)
        }
        .modifier(MenuRowHighlight(shape: .rect(cornerRadius: 6),
                                   foreground: destinations.isEmpty ? .secondary : .primary))
        .disabled(destinations.isEmpty)
        .help(title)
    }

    private struct NativePicker: NSViewRepresentable {
        let destinations: [Destination]
        let connectedNodeID: String?
        let title: String

        final class Coordinator {
            var destinations: [Destination] = []
            var connectedNodeID: String?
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

        func sizeThatFits(_ proposal: ProposedViewSize, nsView: NSPopUpButton, context: Context) -> CGSize? {
            proposal.replacingUnspecifiedDimensions()
        }

        func updateNSView(_ button: NSPopUpButton, context: Context) {
            button.isEnabled = context.environment.isEnabled
            button.setAccessibilityValue(title)

            let cache = context.coordinator
            let catalogChanged = destinations != cache.destinations
            if catalogChanged {
                button.menu?.cancelTrackingWithoutAnimation()
                let menu = NSMenu()
                menu.autoenablesItems = false
                // A pull-down button reserves its first item for the closed button's title.
                menu.addItem(NSMenuItem(title: "Destination", action: nil, keyEquivalent: ""))
                for node in destinations {
                    let item = NSMenuItem(title: node.name, action: nil, keyEquivalent: "")
                    item.representedObject = node.id
                    item.isEnabled = false
                    menu.addItem(item)
                }
                button.menu = menu
                cache.destinations = destinations
            }
            if catalogChanged || connectedNodeID != cache.connectedNodeID {
                for item in button.itemArray.dropFirst() {
                    item.state = (item.representedObject as? String) == connectedNodeID ? .on : .off
                }
                cache.connectedNodeID = connectedNodeID
            }
        }
    }
}
