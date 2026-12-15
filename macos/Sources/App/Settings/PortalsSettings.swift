import DaemonClient
import SwiftUI

extension View {
    func portalPopoverLayout(contentWidth: CGFloat = 288) -> some View {
        frame(width: contentWidth)
            .fixedSize(horizontal: false, vertical: true)
            .padding(16)
            .presentationBackground(.ultraThickMaterial)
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
                        store: store, target: PortalTarget(.portal, id: node.id),
                        defaultName: node.name, shareable: node.shareable == true,
                        subtitle: [node.protocol?.uppercased(), node.endpoint]
                            .compactMap { $0 }.joined(separator: " · "))
                }
                if list.capabilities.contains(.subscriptions) {
                    group(
                        "Subscriptions", items: list.subscriptions,
                        add: list.capabilities.contains(.subscriptionFetch)
                            ? .subscription : nil
                    ) { source in
                        PortalRow(
                            store: store, target: PortalTarget(.subscription, id: source.id),
                            defaultName: source.defaultName, shareable: source.id != "local",
                            count: source.nodeCount)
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
        _ title: String, items: [Item], add: PortalTarget.Kind?, row: @escaping (Item) -> Row
    ) -> some View {
        VStack(spacing: 8) {
            HStack {
                Text(title).font(.headline)
                Spacer()
                if let add { AddButton(store: store, target: add) }
            }
            .padding(.leading, 10).padding(.trailing, 6)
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
            .padding(.leading, 10).padding(.trailing, 6)
            .background(.primary.opacity(0.04), in: .rect(cornerRadius: 12))
        }
    }
}

private struct AddButton: View {
    let store: PortalStore
    let target: PortalTarget.Kind
    private var title: String { target == .portal ? "Add Portal" : "Add Subscription" }
    @State private var editing = false
    @State private var name = ""
    @State private var link = ""

    var body: some View {
        Button {
            editing = true
        } label: {
            Image(systemName: "plus").portalGlassIcon()
        }
        .buttonStyle(.plain)
        .help(title)
        .accessibilityLabel(title)
        .disabled(store.busy && !editing)
        .popover(isPresented: $editing) {
            form
        }
    }

    private var trimmedLink: String { link.trimmingCharacters(in: .whitespacesAndNewlines) }

    private var form: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 8) {
                Text(title).font(.headline)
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
