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
                    let hasUsage = list.subscriptions.contains { $0.usage != nil }
                    group(
                        "Subscriptions", items: list.subscriptions,
                        add: list.capabilities.contains(.subscriptionFetch)
                            ? .subscription(nil) : nil
                    ) { source in
                        let name = PortalSubscription.displayName(
                            id: source.id, host: source.host, names: store.names)
                        return PortalButton(
                            store: store, target: .subscription(source), name: name,
                            hasUsage: hasUsage)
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

    private func group<Item: Identifiable>(
        _ title: String, items: [Item], add: PortalTarget?, row: @escaping (Item) -> PortalButton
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
    case subscription(PortalSubscription?)

    var key: String? {
        switch self {
        case .portal(let node): node?.nameKey
        case .subscription(let source): source?.nameKey
        }
    }

    var deletion: PortalChange? {
        switch self {
        case .portal(let node?): .deleteNode(node.id)
        case .subscription(let source?) where source.id != "local": .deleteSubscription(source.id)
        default: nil
        }
    }

    var title: String {
        switch self {
        case .portal: key == nil ? "Add Portal" : "Edit Portal"
        case .subscription: key == nil ? "Add Subscription" : "Edit Subscription"
        }
    }

    func details(for name: String) -> String {
        let parts: [String?]
        switch self {
        case .portal(let node?):
            parts = [node.protocol?.uppercased(), node.endpoint]
        case .subscription(let source?):
            let updated = source.updated.map {
                "Updated \($0.formatted(.relative(presentation: .named)))"
            }
            parts = [source.host == name ? nil : source.host, updated]
        default: return ""
        }
        return parts.compactMap { $0 }.joined(separator: " · ")
    }
}

private struct PortalButton: View {
    let store: PortalStore
    let target: PortalTarget
    var name = ""
    var hasUsage = false
    @State private var editing = false

    var body: some View {
        HStack(spacing: 12) {
            if target.key != nil {
                HStack(spacing: 8) {
                    Text(verbatim: name).lineLimit(1).truncationMode(.middle)
                    if case .subscription(let source?) = target {
                        Text(source.nodeCount == 1 ? "1 portal" : "\(source.nodeCount) portals")
                            .foregroundStyle(.secondary)
                            .fixedSize()
                    }
                }
                Spacer(minLength: 0)
                if case .subscription(let source?) = target {
                    if let announcement = source.announcement {
                        ProviderAnnouncement(name: name, message: announcement)
                            .frame(width: 20)
                    }
                    if hasUsage {
                        ZStack {
                            if let usage = source.usage {
                                SubscriptionUsageButton(usage: usage)
                            }
                        }
                        .frame(width: 20)
                    }
                }
            }
            Group {
                if target.key == nil {
                    Button {
                        editing = true
                    } label: {
                        Image(systemName: "plus")
                    }
                    .buttonStyle(.glass)
                    .buttonBorderShape(.circle)
                    .controlSize(.small)
                } else {
                    Button {
                        editing = true
                    } label: {
                        Image(systemName: "slider.horizontal.3")
                            .frame(width: 20, height: 24)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.borderless)
                    .foregroundStyle(Color.primary.opacity(0.8))
                }
            }
            .help(target.title)
            .accessibilityLabel(target.key == nil ? target.title : "Edit \(name)")
            .disabled(store.busy && !editing)
            .popover(isPresented: $editing) {
                PortalEditor(store: store, target: target, originalName: name)
            }
        }
    }
}

private struct ProviderAnnouncement: View {
    let name: String
    let message: String
    @State private var showing = false

    var body: some View {
        Button("Provider Announcement", systemImage: "megaphone") {
            showing.toggle()
        }
        .labelStyle(.iconOnly)
        .buttonStyle(.borderless)
        .foregroundStyle(Color.primary.opacity(0.8))
        .help("Show Provider Announcement")
        .accessibilityLabel("Announcement from \(name)")
        .popover(isPresented: $showing) {
            VStack(alignment: .leading, spacing: 8) {
                Text("Announcement from \(name)")
                    .font(.headline)
                    .lineLimit(2)
                ScrollView {
                    Text(verbatim: message)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .scrollBounceBehavior(.basedOnSize)
                .frame(maxHeight: 240)
                .fixedSize(horizontal: false, vertical: true)
            }
            .padding(16)
            .frame(width: 320)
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

    init(store: PortalStore, target: PortalTarget, originalName: String) {
        self.store = store
        self.target = target
        self.originalName = originalName
        _name = State(initialValue: originalName)
    }

    private var trimmedLink: String { link.trimmingCharacters(in: .whitespacesAndNewlines) }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 8) {
                Text(target.title).font(.headline)
                Spacer()
                if store.busy, target.key == nil { ProgressView().controlSize(.small) }
                if case .subscription(let source?) = target, source.id != "local",
                    store.list?.capabilities.contains(.subscriptionFetch) == true
                {
                    Button("Refresh", systemImage: "arrow.clockwise") {
                        Task { await store.update(.refreshSubscription(source.id)) }
                    }
                    .labelStyle(.iconOnly)
                    .buttonStyle(.glass)
                    .buttonBorderShape(.circle)
                    .symbolEffect(.rotate, options: .repeating, isActive: store.busy)
                    .disabled(store.busy)
                    .help("Refresh Subscription")
                }
            }
            VStack(alignment: .leading, spacing: 8) {
                switch target {
                case .portal(nil):
                    SecureField("Config link", text: $link).accessibilityLabel("Config link")
                case .subscription(nil):
                    SecureField("Subscription URL", text: $link)
                        .accessibilityLabel("Subscription URL")
                default: EmptyView()
                }
                TextField("Name (optional)", text: $name).accessibilityLabel("Name")
                let details = target.details(for: name)
                if !details.isEmpty {
                    Text(verbatim: details)
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
            .textFieldStyle(.roundedBorder)
            .controlSize(.large)
            HStack(spacing: 8) {
                if let deletion = target.deletion,
                    store.list?.capabilities.contains(.portalDeletion) == true
                {
                    Button("Delete", role: .destructive) {
                        dismiss()
                        Task { await store.update(deletion) }
                    }
                    .foregroundStyle(.red)
                    .disabled(store.busy)
                }
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button(target.key == nil ? "Add" : "Done", action: save)
                    .buttonStyle(.glassProminent)
                    .keyboardShortcut(.defaultAction)
                    .disabled(target.key == nil && trimmedLink.isEmpty)
            }
            .buttonStyle(.glass)
            .buttonBorderShape(.capsule)
        }
        .disabled(store.busy && target.key == nil)
        .interactiveDismissDisabled(store.busy && target.key == nil)
        .padding(20)
        .frame(width: 320)
    }

    private func save() {
        if let key = target.key {
            if name != originalName { store.rename(key, to: name) }
            dismiss()
            return
        }
        let change: PortalChange =
            switch target {
            case .portal: .importNode(trimmedLink)
            case .subscription: .addSubscription(trimmedLink)
            }
        Task {
            if await store.update(change, name: name) { dismiss() }
        }
    }
}
