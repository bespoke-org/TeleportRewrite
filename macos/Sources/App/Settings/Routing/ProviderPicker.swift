import DaemonClient
import SwiftUI

struct ProviderOption: Equatable {
    let id: RoutingSource
    let name: String
    let selected: Bool
    let available: Bool

    static func options(for routing: Routing, list: DestinationList?, names: [String: String])
        -> [Self]
    {
        var used: Set<String> = ["off"]
        var suffix: [String: Int] = [:]
        return routing.sources.map { provider in
            let source = provider.source
            let subscription = list?.uniqueSubscription(id: source.id)
            let title =
                names[PortalSubscription.nameKey(source.id)] ?? subscription?.defaultName
                ?? PortalSubscription.fallbackName(source.id)
            let label = provider.portal.map { "\(title) — \($0)" } ?? title
            // Display names, including “Off”, need not be unique. Never expose a subscription ID.
            var name = label
            var number = suffix[label] ?? 1
            while !used.insert(name.lowercased()).inserted {
                number += 1
                name = "\(label) (\(number))"
            }
            suffix[label] = number
            return Self(
                id: source, name: name, selected: provider.selected,
                available: subscription?.fetchedAtMs == source.fetchedAtMs)
        }
    }
}

struct ProviderPicker: View {
    let routing: RoutingStore
    let options: [ProviderOption]
    let capabilities: Set<PortalCapability>
    private var current: ProviderOption? { options.first(where: \.selected) }

    private var pickerHelp: String {
        if routing.snapshot?.unconfirmed == true { return RoutingStore.savedWarning }
        if options.isEmpty { return "No subscription provides TCP rules." }
        if let current {
            return "Use TCP rules from \(current.name) for all portals. \(Route.scope)"
        }
        return "Provider rules are off. Local rules still apply. \(Route.scope)"
    }

    var body: some View {
        HStack(spacing: 8) {
            Text("Add provider rules").fixedSize()
            Spacer()
            HStack(spacing: 8) {
                Text(verbatim: current?.name ?? "Off").lineLimit(1).truncationMode(.middle)
                Image(systemName: "chevron.up.chevron.down")
                    .font(.system(size: 10, weight: .semibold)).foregroundStyle(.secondary)
                    .frame(width: 16)
            }
            .padding(.leading, 18).padding(.trailing, 6)
            .frame(height: 24)
            .accessibilityHidden(true)
            .glassEffect(.regular, in: .capsule)
            .overlay {
                ProviderPopUp(options: options) { source in
                    Task { await routing.update(.source(source)) }
                }
            }
            .disabled(options.isEmpty || !capabilities.contains(.setRoutingSource))
            .help(pickerHelp)
        }
        .routingRowStyle()
    }
}

private struct ProviderPopUp: NSViewRepresentable {
    let options: [ProviderOption]
    let select: (RoutingSource?) -> Void

    func makeNSView(context: Context) -> Button {
        let button = Button(frame: .zero, pullsDown: false)
        // Let AppKit position the menu over the selection without drawing its opaque bezel.
        button.isTransparent = true
        button.borderShape = .capsule
        button.font = .systemFont(ofSize: NSFont.systemFontSize)
        button.lineBreakMode = .byTruncatingMiddle
        button.autoenablesItems = false
        button.setAccessibilityLabel("Add provider rules")
        button.menu?.delegate = button
        button.target = button
        button.action = #selector(Button.choose)
        return button
    }

    func updateNSView(_ button: Button, context: Context) {
        button.select = select
        button.isEnabled = context.environment.isEnabled
        if button.options != options {
            button.options = options
            button.removeAllItems()
            button.addItem(withTitle: "Off")
            for option in options {
                button.addItem(withTitle: option.name)
                button.lastItem?.representedObject = option.id
                button.lastItem?.isEnabled = option.available
            }
        }
        let index = options.firstIndex(where: \.selected).map { $0 + 1 } ?? 0
        if button.indexOfSelectedItem != index { button.selectItem(at: index) }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView button: Button, context: Context)
        -> CGSize?
    {
        proposal.replacingUnspecifiedDimensions()
    }

    final class Button: NSPopUpButton, NSMenuDelegate {
        var select: ((RoutingSource?) -> Void)?
        var options: [ProviderOption]?

        func menuNeedsUpdate(_ menu: NSMenu) {
            // The native menu starts 12 pt before the capsule to fit its checkmark.
            // Keep the trailing edges flush when the current title is the longest.
            menu.minimumWidth = bounds.width + 12
        }

        @objc func choose() {
            guard isEnabled, let options, let item = selectedItem, item.isEnabled else { return }
            let source = item.representedObject as? RoutingSource
            if indexOfSelectedItem != 0 {
                guard let source, options.contains(where: { $0.id == source && $0.available })
                else { return }
            }
            guard source != options.first(where: \.selected)?.id else { return }
            select?(source)
        }
    }
}
