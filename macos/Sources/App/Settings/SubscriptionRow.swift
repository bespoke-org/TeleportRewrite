import DaemonClient
import SwiftUI

struct SubscriptionRow: View {
    let store: PortalStore
    let source: PortalSubscription
    @State private var showing = false

    var body: some View {
        let name = store.names[source.nameKey] ?? source.defaultName
        HStack(spacing: 8) {
            Text(verbatim: name).lineLimit(1).truncationMode(.middle)
            Text(source.nodeCount == 1 ? "1 portal" : "\(source.nodeCount) portals")
                .foregroundStyle(.secondary).fixedSize()
            Spacer(minLength: 0)
            Button {
                showing.toggle()
            } label: {
                Image(systemName: "slider.horizontal.3")
                    .frame(width: 20, height: 24)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.borderless)
            .symbolRenderingMode(.monochrome)
            .foregroundStyle(.secondary, .tertiary)
            .help("Edit Subscription")
            .accessibilityLabel("Edit \(name)")
            .disabled(store.busy && !showing)
            .popover(isPresented: $showing, arrowEdge: .trailing) {
                SubscriptionDetails(store: store, id: source.id)
                    .presentationBackground(.ultraThickMaterial)
            }
        }
    }
}

private struct SubscriptionDetails: View {
    let store: PortalStore
    let id: String
    @Environment(\.dismiss) private var dismiss
    @State private var editing = false
    @State private var draft = ""
    @State private var hoveringTitle = false
    @State private var hoveringDelete = false
    @State private var deleting = false
    @FocusState private var typing: Bool

    var body: some View {
        if let list = store.list, let source = list.subscriptions.first(where: { $0.id == id }) {
            let name = store.names[source.nameKey] ?? source.defaultName
            let canDelete = id != "local" && list.capabilities.contains(.portalDeletion)
            let canRefresh = id != "local" && list.capabilities.contains(.subscriptionFetch)
            VStack(alignment: .leading, spacing: 14) {
                header(source, name: name)
                if source.usage != nil || source.announcement != nil { Divider() }
                if let usage = source.usage { usageView(usage) }
                if let message = source.announcement {
                    VStack(alignment: .leading, spacing: 5) {
                        Text("Announcement").font(.headline)
                        ScrollView {
                            Text(verbatim: message).foregroundStyle(.secondary).lineSpacing(1)
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        .scrollBounceBehavior(.basedOnSize)
                        .frame(maxHeight: 180)
                        .fixedSize(horizontal: false, vertical: true)
                    }
                }
                if canDelete || canRefresh || source.updated != nil {
                    footer(source, canDelete: canDelete, canRefresh: canRefresh)
                }
            }
            .padding(16).frame(width: 320).fixedSize(horizontal: false, vertical: true)
            .alert("Delete \(name)?", isPresented: $deleting) {
                Button("Delete", role: .destructive) {
                    dismiss()
                    Task { await store.update(.deleteSubscription(id)) }
                }
                Button("Cancel", role: .cancel) {}
            } message: {
                Text(
                    "This removes the subscription and its portals from Teleport. Portals available from other sources will remain."
                )
            }
        }
    }

    private func header(_ source: PortalSubscription, name: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            if editing {
                HStack(spacing: 6) {
                    TextField("Name", text: $draft, prompt: Text(verbatim: source.defaultName))
                        .labelsHidden()
                        .textFieldStyle(.roundedBorder)
                        .focused($typing)
                        .onSubmit { saveName(source) }
                        .onExitCommand { editing = false }
                        .onAppear { typing = true }
                    Button {
                        saveName(source)
                    } label: {
                        Label("Save Name", systemImage: "checkmark")
                    }
                    .labelStyle(.iconOnly).buttonBorderShape(.circle)
                    .buttonStyle(.glassProminent).controlSize(.small)
                }
            } else {
                Button {
                    draft = store.names[source.nameKey] ?? ""
                    editing = true
                    hoveringTitle = false
                } label: {
                    HStack(spacing: 6) {
                        Text(verbatim: name).font(.title2.weight(.semibold))
                            .lineLimit(1).truncationMode(.middle)
                        Image(systemName: "pencil").foregroundStyle(.secondary)
                            .opacity(hoveringTitle ? 1 : 0)
                    }.contentShape(Rectangle())
                }.buttonStyle(.plain)
                    .onHover { hoveringTitle = $0 }
                    .help("Rename Subscription").accessibilityHint("Rename subscription")
            }
            if let host = source.host, host != name {
                Text(verbatim: host).font(.callout).foregroundStyle(.secondary)
                    .lineLimit(1).truncationMode(.middle)
            }
        }
    }

    private func saveName(_ source: PortalSubscription) {
        store.rename(source.nameKey, to: draft)
        editing = false
    }

    private func usageView(_ usage: SubscriptionUsage) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            if let summary = usage.trafficSummary {
                HStack {
                    Text("Data usage").font(.headline)
                    Spacer()
                    Text(verbatim: summary).foregroundStyle(.secondary).monospacedDigit()
                }
            }
            if let fraction = usage.fractionUsed {
                ProgressView(value: fraction).controlSize(.small)
                    .progressViewStyle(.linear).accessibilityLabel("Data usage")
            }
            if let date = usage.expiresAt {
                Text("Expiration · \(date.formatted(date: .abbreviated, time: .omitted))")
                    .font(.callout).foregroundStyle(.secondary)
                    .help(date.formatted(date: .abbreviated, time: .shortened))
            }
        }
    }

    private func footer(_ source: PortalSubscription, canDelete: Bool, canRefresh: Bool)
        -> some View
    {
        VStack(spacing: 10) {
            Divider()
            HStack(spacing: 8) {
                if canDelete {
                    Button {
                        deleting = true
                    } label: {
                        Image(systemName: "trash")
                            .foregroundStyle(
                                hoveringDelete ? Color.red : Color.secondary)
                    }
                    .onHover { hoveringDelete = $0 }
                    .help("Delete Subscription…")
                    .accessibilityLabel("Delete Subscription")
                }
                Spacer(minLength: 0)
                if let date = source.updated {
                    Text("Updated \(date.formatted(.relative(presentation: .named)))")
                        .font(.callout).foregroundStyle(.secondary)
                }
                if canRefresh {
                    Button {
                        Task { await store.update(.refreshSubscription(id)) }
                    } label: {
                        Image(systemName: "arrow.clockwise")
                            .symbolEffect(.rotate, options: .repeating, isActive: store.busy)
                    }
                    .help("Refresh Subscription").accessibilityLabel("Refresh Subscription")
                }
            }
            .buttonStyle(.glass).buttonBorderShape(.circle)
            .disabled(store.busy)
        }
    }
}

extension SubscriptionUsage {
    var fractionUsed: Double? {
        guard let usedBytes, let totalBytes, totalBytes > 0 else { return nil }
        return min(1, max(0, Double(usedBytes) / Double(totalBytes)))
    }

    var trafficSummary: String? {
        func bytes(_ count: Int64) -> String {
            count.formatted(.byteCount(style: .binary, spellsOutZero: false))
        }
        guard usedBytes != nil || totalBytes != nil else { return nil }
        let used = usedBytes.map(bytes) ?? "Unknown"
        let total = totalBytes.map { $0 == 0 ? "Unlimited" : bytes($0) } ?? "Unknown"
        return "\(used) of \(total)"
    }
}
