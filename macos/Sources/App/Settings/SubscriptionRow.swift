import DaemonClient
import SwiftUI

extension PortalRow {
    init(store: PortalStore, subscription: PortalSubscription) {
        self.init(
            store: store, target: PortalTarget(.subscription, id: subscription.id),
            defaultName: subscription.defaultName, shareable: subscription.id != "local",
            count: subscription.nodeCount)
    }
}

struct SubscriptionDetails: View {
    let store: PortalStore
    let source: PortalSubscription
    @Environment(\.openURL) private var openURL

    var body: some View {
        let canRefresh =
            source.id != "local" && store.list?.capabilities.contains(.subscriptionFetch) == true
        let hasLinks = source.supportURL != nil || source.accountURL != nil
        if source.usage != nil || source.announcement != nil || hasLinks { Divider() }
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
        if hasLinks {
            HStack(spacing: 16) {
                if let url = source.supportURL {
                    Button("Support", systemImage: "arrow.up.right") { openURL(url) }
                }
                if let url = source.accountURL {
                    Button("Account", systemImage: "arrow.up.right") { openURL(url) }
                }
            }
            .buttonStyle(.link)
            .disabled(store.busy)
        }
        if canRefresh || source.updated != nil {
            footer(canRefresh: canRefresh)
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

    private func footer(canRefresh: Bool) -> some View {
        VStack(spacing: 10) {
            Divider()
            HStack(spacing: 8) {
                if let date = source.updated {
                    Text("Updated \(date.formatted(.relative(presentation: .named)))")
                        .font(.callout).foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
                if canRefresh {
                    PortalActionButton(
                        title: "Refresh", icon: "arrow.clockwise", refreshing: store.busy
                    ) {
                        await store.update(.refreshSubscription(source.id))
                    }
                    .fixedSize()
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
