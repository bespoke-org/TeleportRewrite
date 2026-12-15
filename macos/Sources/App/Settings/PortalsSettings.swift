import DaemonClient
import SwiftUI

extension View {
    func portalPopoverLayout(contentWidth: CGFloat = 288) -> some View {
        frame(width: contentWidth)
            .fixedSize(horizontal: false, vertical: true)
            .padding(16)
    }
}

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
                    add: list.capabilities.contains(.nodeImport) ? .portal : nil
                ) { node in
                    PortalRow(
                        store: store, name: node.displayName(store.names),
                        target: ShareTarget(.portal, id: node.id)
                    ) { draft in
                        StandaloneDetails(store: store, node: node, draft: draft)
                    }
                }
                if list.capabilities.contains(.subscriptions) {
                    group(
                        "Subscriptions", items: list.subscriptions,
                        add: list.capabilities.contains(.subscriptionFetch)
                            ? .subscription : nil
                    ) { source in
                        PortalRow(
                            store: store, name: store.names[source.nameKey] ?? source.defaultName,
                            target: ShareTarget(.subscription, id: source.id),
                            count: source.nodeCount
                        ) { draft in
                            SubscriptionDetails(store: store, id: source.id, draft: draft)
                        }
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
        _ title: String, items: [Item], add: AddTarget?, row: @escaping (Item) -> Row
    ) -> some View {
        VStack(spacing: 8) {
            HStack {
                Text(title).font(.headline)
                Spacer()
                if let add { AddButton(store: store, target: add) }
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

private struct StandaloneDetails: View {
    let store: PortalStore
    let node: Destination
    @Binding var draft: String?

    var body: some View {
        let details = [node.protocol?.uppercased(), node.endpoint].compactMap { $0 }
            .joined(separator: " · ")
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            PortalTitle(
                store: store, nameKey: node.nameKey, defaultName: node.name,
                subtitle: details, renameLabel: "Rename Portal", draft: $draft)
            Spacer(minLength: 0)
            if store.list?.capabilities.contains(.portalDeletion) == true {
                PortalDeleteButton(
                    store: store, name: node.displayName(store.names),
                    label: "Delete Portal",
                    message: "This removes the standalone portal from Teleport.",
                    change: .deleteNode(node.id))
            }
        }
        .portalPopoverLayout()
    }
}

private enum AddTarget {
    case portal, subscription

    var title: String {
        switch self {
        case .portal: "Add Portal"
        case .subscription: "Add Subscription"
        }
    }
}

private struct AddButton: View {
    let store: PortalStore
    let target: AddTarget
    @State private var editing = false
    @State private var name = ""
    @State private var link = ""

    var body: some View {
        Button {
            editing = true
        } label: {
            Image(systemName: "plus")
        }
        .buttonStyle(.glass)
        .buttonBorderShape(.circle)
        .controlSize(.small)
        .help(target.title)
        .accessibilityLabel(target.title)
        .disabled(store.busy && !editing)
        .popover(isPresented: $editing) {
            form.presentationBackground(.ultraThickMaterial)
        }
    }

    private var trimmedLink: String { link.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var form: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 8) {
                Text(target.title).font(.headline)
                Spacer()
                if store.busy { ProgressView().controlSize(.small) }
            }
            Grid(alignment: .leading, horizontalSpacing: 10, verticalSpacing: 8) {
                GridRow {
                    let label = target == .portal ? "Config link" : "Subscription URL"
                    Text("Link").font(.callout).accessibilityHidden(true)
                    SecureField("", text: $link).accessibilityLabel(label)
                }
                GridRow {
                    Text("Name").font(.callout).accessibilityHidden(true)
                    TextField("Optional", text: $name).accessibilityLabel("Name (optional)")
                }
            }
            .textFieldStyle(.roundedBorder)
            .controlSize(.large)
            HStack(spacing: 8) {
                Spacer()
                Button("Cancel", action: clearAndClose).keyboardShortcut(.cancelAction)
                Button("Add", action: save)
                    .buttonStyle(.glassProminent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(trimmedLink.isEmpty)
            }
            .buttonStyle(.glass)
            .buttonBorderShape(.capsule)
        }
        .disabled(store.busy)
        .onExitCommand { if !store.busy { clearAndClose() } }
        .interactiveDismissDisabled(store.busy)
        .portalPopoverLayout()
    }

    private func clearAndClose() {
        editing = false
        link = ""
        name = ""
    }

    private func save() {
        let change: PortalChange =
            switch target {
            case .portal: .importNode(trimmedLink)
            case .subscription: .addSubscription(trimmedLink)
            }
        Task {
            if await store.update(change, name: name) { clearAndClose() }
        }
    }
}
