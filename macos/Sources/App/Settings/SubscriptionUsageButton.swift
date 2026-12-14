import DaemonClient
import SwiftUI

extension SubscriptionUsage {
    var fractionUsed: Double? {
        guard let usedBytes, let totalBytes, totalBytes > 0 else { return nil }
        return min(1, Double(usedBytes) / Double(totalBytes))
    }

    var trafficSummary: String? {
        func bytes(_ count: Int64) -> String {
            count.formatted(.byteCount(style: .binary, spellsOutZero: false))
        }
        guard usedBytes != nil || totalBytes != nil else { return nil }
        let used = usedBytes.map(bytes) ?? "Unknown"
        let total = totalBytes.map { $0 == 0 ? "Unlimited" : bytes($0) } ?? "Unknown"
        return "Used \(used) / \(total)"
    }

    func expirationSummary(now: Date = .now) -> String? {
        guard let expiresAt else { return nil }
        let date = expiresAt.formatted(date: .abbreviated, time: .shortened)
        return expiresAt <= now ? "Expired \(date)" : "Expires \(date)"
    }
}

struct SubscriptionUsageButton: View {
    let usage: SubscriptionUsage
    @State private var showsDetails = false

    private var summary: String {
        [usage.trafficSummary, usage.expirationSummary()].compactMap { $0 }.joined(separator: "\n")
    }

    var body: some View {
        Button {
            showsDetails.toggle()
        } label: {
            ZStack {
                Circle().stroke(.secondary.opacity(0.2), lineWidth: 2)
                if let fraction = usage.fractionUsed {
                    Circle()
                        .trim(from: 0, to: fraction)
                        .stroke(.secondary, style: StrokeStyle(lineWidth: 2, lineCap: .round))
                        .rotationEffect(.degrees(-90))
                } else {
                    Image(systemName: usage.totalBytes == 0 ? "infinity" : "questionmark")
                        .font(.system(size: 9, weight: .medium))
                        .foregroundStyle(.secondary)
                }
            }
            .frame(width: 16, height: 16)
            .frame(width: 20, height: 24)
            .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .help(summary)
        .accessibilityLabel("Subscription traffic usage")
        .accessibilityValue(summary)
        .popover(isPresented: $showsDetails, arrowEdge: .bottom) {
            Text(verbatim: summary)
                .monospacedDigit()
                .lineSpacing(4)
                .padding(12)
        }
    }
}
