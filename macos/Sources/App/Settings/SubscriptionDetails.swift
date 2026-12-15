import DaemonClient
import SwiftUI

struct SubscriptionDetails: View {
    let store: PortalStore
    let id: String
    @Binding var draft: String?
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var refreshed = false

    var body: some View {
        if let list = store.list, let source = list.subscriptions.first(where: { $0.id == id }) {
            let name = store.names[source.nameKey] ?? source.defaultName
            let canDelete = id != "local" && list.capabilities.contains(.portalDeletion)
            let canRefresh = id != "local" && list.capabilities.contains(.subscriptionFetch)
            VStack(alignment: .leading, spacing: 14) {
                HStack(alignment: .firstTextBaseline, spacing: 12) {
                    PortalTitle(
                        store: store, nameKey: source.nameKey, defaultName: source.defaultName,
                        subtitle: source.host == name ? nil : source.host,
                        renameLabel: "Rename Subscription", draft: $draft)
                    Spacer(minLength: 0)
                    if canDelete {
                        PortalDeleteButton(
                            store: store, name: name,
                            label: "Delete Subscription",
                            message:
                                "This removes the subscription and its portals from Teleport. Portals available from other sources will remain.",
                            change: .deleteSubscription(id))
                    }
                }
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
                if canRefresh || source.updated != nil {
                    footer(source, canRefresh: canRefresh)
                }
            }
            .portalPopoverLayout()
        }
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

    private func footer(_ source: PortalSubscription, canRefresh: Bool) -> some View {
        VStack(spacing: 10) {
            Divider()
            HStack(spacing: 8) {
                if let date = source.updated {
                    Text("Updated \(date.formatted(.relative(presentation: .named)))")
                        .font(.callout).foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
                if canRefresh {
                    Button {
                        refreshed = false
                        Task { refreshed = await store.update(.refreshSubscription(id)) }
                    } label: {
                        Label {
                            Text("Refresh")
                        } icon: {
                            Image(systemName: refreshed ? "checkmark" : "arrow.clockwise")
                                .contentTransition(
                                    reduceMotion ? .identity : .symbolEffect(.replace)
                                )
                                .symbolEffect(
                                    .rotate, options: .repeating,
                                    isActive: store.busy && !reduceMotion
                                )
                                .frame(width: 14)
                        }
                    }
                    .labelStyle(.titleAndIcon)
                    .accessibilityLabel(store.busy ? "Refreshing…" : "Refresh")
                    .accessibilityValue(refreshed ? "Refreshed" : "")
                    .buttonStyle(.glass).buttonBorderShape(.capsule)
                    .fixedSize()
                    .animation(reduceMotion ? nil : .smooth(duration: 0.22), value: refreshed)
                    .task(id: refreshed) {
                        guard refreshed else { return }
                        try? await Task.sleep(for: .seconds(2))
                        if !Task.isCancelled { refreshed = false }
                    }
                    .help("Refresh Subscription")
                }
            }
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
