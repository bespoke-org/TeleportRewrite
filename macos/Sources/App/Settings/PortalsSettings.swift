import DaemonClient
import SwiftUI

struct PortalsSettings: View {
    let store: PortalStore
    @Environment(\.pixelLength) private var pixelLength
    @State private var height: CGFloat = 240
    @State private var hasScrolled = false
    private let edgeInset: CGFloat = 12

    var body: some View {
        Group {
            if let list = store.list {
                portalList(list)
            } else if store.busy {
                ProgressView().frame(maxWidth: .infinity, minHeight: 180)
            } else {
                VStack(spacing: 12) {
                    Text("Couldn’t load portals").foregroundStyle(.secondary)
                    Button("Try Again") { Task { await store.load() } }
                }
                .frame(maxWidth: .infinity, minHeight: 180)
            }
        }
        .task { await store.load() }
        .alert(
            "Portals",
            isPresented: Binding(
                get: { store.notice != nil }, set: { if !$0 { store.notice = nil } }
            )
        ) {
            Button("OK") { store.notice = nil }
        } message: {
            Text(verbatim: store.notice ?? "")
        }
    }

    private func portalList(_ list: DestinationList) -> some View {
        ScrollView {
            VStack(spacing: 24) {
                group(
                    "Standalone", items: list.standalone,
                    add: list.capabilities.contains(.nodeImport) ? .portal(nil) : nil
                ) { node in
                    PortalButton(
                        store: store, target: .portal(node), name: node.displayName(store.names))
                }
                if list.capabilities.contains(.subscriptions) {
                    group(
                        "Subscriptions", items: list.subscriptions,
                        add: list.capabilities.contains(.subscriptionFetch)
                            ? .addSubscription : nil
                    ) { source in
                        SubscriptionRow(store: store, source: source)
                    }
                }
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 20 - edgeInset)
            .onGeometryChange(for: CGFloat.self) {
                $0.size.height
            } action: {
                height = min(572, $0.rounded(.up) + 2 * edgeInset)
            }
        }
        .scrollBounceBehavior(.basedOnSize)
        .onScrollPhaseChange { _, phase in
            if phase.isScrolling { hasScrolled = true }
        }
        .mask {
            // AppKit flashes overlay scrollbars on resize. Reveal the margin on first scroll.
            HStack(spacing: 0) {
                Rectangle().frame(width: 20)
                RoundedRectangle(cornerRadius: 12)
                Rectangle().frame(width: 20)
                    .opacity(hasScrolled || NSScroller.preferredScrollerStyle == .legacy ? 1 : 0)
            }
        }
        .padding(.vertical, edgeInset)
        .frame(height: height)
    }

    private func group<Item: Identifiable, Row: View>(
        _ title: String, items: [Item], add: PortalTarget?, row: @escaping (Item) -> Row
    ) -> some View {
        VStack(spacing: 8) {
            HStack {
                Text(title).font(.headline)
                Spacer()
                if let add { PortalButton(store: store, target: add) }
            }
            .padding(.horizontal, 10)
            VStack(spacing: 0) {
                if items.isEmpty {
                    Text("None").foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, minHeight: 36, alignment: .leading)
                }
                ForEach(items) { item in
                    row(item)
                        .frame(height: 36)
                        .overlay(alignment: .top) {
                            if item.id != items.first?.id {
                                Rectangle().fill(Color(nsColor: .separatorColor))
                                    .frame(height: pixelLength)
                            }
                        }
                }
            }
            .padding(.horizontal, 10)
            .background(.primary.opacity(0.04), in: .rect(cornerRadius: 12))
        }
    }
}

private enum PortalTarget {
    case portal(Destination?)
    case addSubscription

    var node: Destination? {
        if case .portal(let node) = self { return node }
        return nil
    }

    var title: String {
        switch self {
        case .portal(let node): node == nil ? "Add Portal" : "Edit Portal"
        case .addSubscription: "Add Subscription"
        }
    }
}

private struct PortalButton: View {
    let store: PortalStore
    let target: PortalTarget
    var name = ""
    @State private var editing = false

    var body: some View {
        HStack(spacing: 12) {
            if target.node != nil {
                Text(verbatim: name).lineLimit(1).truncationMode(.middle)
                Spacer(minLength: 0)
                editorButton
                    .buttonStyle(.borderless)
                    .symbolRenderingMode(.monochrome)
                    .foregroundStyle(.secondary, .tertiary)
            } else {
                editorButton
                    .buttonStyle(.glass)
                    .buttonBorderShape(.circle)
                    .controlSize(.small)
            }
        }
    }

    private var editorButton: some View {
        Button {
            editing = true
        } label: {
            if target.node == nil {
                Image(systemName: "plus")
            } else {
                Image(systemName: "slider.horizontal.3")
                    .frame(width: 20, height: 24)
                    .contentShape(Rectangle())
            }
        }
        .help(target.title)
        .accessibilityLabel(target.node == nil ? target.title : "Edit \(name)")
        .disabled(store.busy && !editing)
        .popover(isPresented: $editing) {
            PortalEditor(store: store, target: target)
        }
    }
}

private struct PortalEditor: View {
    let store: PortalStore
    let target: PortalTarget
    let originalName: String
    @State private var name: String
    @State private var link = ""
    @Environment(\.dismiss) private var dismiss

    init(store: PortalStore, target: PortalTarget) {
        self.store = store
        self.target = target
        originalName = target.node?.displayName(store.names) ?? ""
        _name = State(initialValue: originalName)
    }

    private var trimmedLink: String { link.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 8) {
                Text(target.title).font(.headline)
                Spacer()
                if store.busy, target.node == nil { ProgressView().controlSize(.small) }
            }
            VStack(alignment: .leading, spacing: 8) {
                switch target {
                case .portal(nil):
                    SecureField("Config link", text: $link).accessibilityLabel("Config link")
                case .addSubscription:
                    SecureField("Subscription URL", text: $link)
                        .accessibilityLabel("Subscription URL")
                default: EmptyView()
                }
                TextField("Name (optional)", text: $name)
                    .accessibilityLabel("Name")
                if let node = target.node {
                    let details = [node.protocol?.uppercased(), node.endpoint].compactMap { $0 }
                        .joined(separator: " · ")
                    if !details.isEmpty {
                        Text(verbatim: details)
                            .font(.callout)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                }
            }
            .textFieldStyle(.roundedBorder)
            .controlSize(.large)
            HStack(spacing: 8) {
                if let node = target.node,
                    store.list?.capabilities.contains(.portalDeletion) == true
                {
                    Button("Delete", role: .destructive) {
                        dismiss()
                        Task { await store.update(.deleteNode(node.id)) }
                    }
                    .foregroundStyle(.red)
                    .disabled(store.busy)
                }
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button(target.node == nil ? "Add" : "Done", action: save)
                    .buttonStyle(.glassProminent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(target.node == nil && trimmedLink.isEmpty)
            }
            .buttonStyle(.glass)
            .buttonBorderShape(.capsule)
        }
        .disabled(store.busy && target.node == nil)
        .interactiveDismissDisabled(store.busy && target.node == nil)
        .padding(20)
        .frame(width: 320)
    }

    private func save() {
        if let node = target.node {
            if name != originalName { store.rename(node.nameKey, to: name) }
            dismiss()
            return
        }
        let change: PortalChange =
            switch target {
            case .portal: .importNode(trimmedLink)
            case .addSubscription: .addSubscription(trimmedLink)
            }
        Task {
            if await store.update(change, name: name) { dismiss() }
        }
    }
}
