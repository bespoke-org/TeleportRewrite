import DaemonClient
import SwiftUI

struct RoutingSettings: View {
    let store: PortalStore
    let selected: Bool

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 12) {
                Text("Provider TCP rules").font(.headline)
                Text(
                    "Choose which subscriptions can block TCP traffic or send it outside the VPN. Direct connections expose your IP address. UDP is unchanged."
                )
                .foregroundStyle(.secondary)
                if let list = store.list {
                    let sources = list.subscriptions.filter {
                        $0.tcpRouting != nil && list.uniqueSubscription(id: $0.id) != nil
                    }
                    if !list.capabilities.contains(.subscriptionTcpRouting) {
                        Text("Update Teleport’s background service to use TCP routing.")
                    } else if sources.isEmpty {
                        Text("No supported TCP rules. Add or refresh a subscription in Portals.")
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(sources) { source in
                            if let routing = source.tcpRouting, let fetched = source.fetchedAtMs {
                                subscription(source, routing, fetched)
                            }
                        }
                        Text(
                            "Changes apply on the next connection. With the VPN kill switch on, direct matches use the tunnel instead."
                        )
                        .font(.callout).foregroundStyle(.secondary)
                    }
                } else if store.busy {
                    ProgressView().frame(maxWidth: .infinity)
                } else {
                    Button("Reload Subscriptions") { Task { await store.load() } }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(20)
        }
        .scrollBounceBehavior(.basedOnSize)
        .frame(maxHeight: 540)
        .task(id: selected) { if selected { await store.load() } }
        .alert(
            "Routing",
            isPresented: Binding(
                get: { selected && store.notice != nil }, set: { if !$0 { store.notice = nil } }
            )
        ) {
            Button("OK") { store.notice = nil }
        } message: {
            Text(verbatim: store.notice ?? "")
        }
    }

    private func subscription(
        _ source: PortalSubscription, _ routing: TcpRouting, _ fetched: UInt64
    ) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Toggle(
                isOn: Binding(
                    get: { routing.enabled },
                    set: { enabled in
                        Task {
                            await store.update(
                                .setTcpRouting(source.id, enabled: enabled, fetchedAtMs: fetched))
                        }
                    }
                )
            ) {
                VStack(alignment: .leading, spacing: 3) {
                    Text(verbatim: store.names[source.nameKey] ?? source.defaultName).lineLimit(1)
                    Text("\(routing.portals) of \(source.nodeCount) portals")
                        .foregroundStyle(.secondary).font(.callout)
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
            .toggleStyle(.switch).disabled(
                store.busy || (!routing.enabled && routing.direct == nil))
            if routing.direct == nil {
                Text(
                    "The list of direct matches is too large to display. Routing can only be turned off."
                )
                .foregroundStyle(.secondary)
            } else if let direct = routing.direct, !direct.isEmpty {
                DisclosureGroup("Direct matches (\(direct.count))") {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(
                            "Matches can use the name reported by an app or detected in HTTP or TLS traffic."
                        ).foregroundStyle(.secondary)
                        Text(verbatim: direct.map(Self.describe).joined(separator: "\n"))
                            .textSelection(.enabled)
                    }.frame(maxWidth: .infinity, alignment: .leading).padding(.top, 4)
                }.font(.callout)
            }
        }
        .padding(12)
        .background(.primary.opacity(0.04), in: .rect(cornerRadius: 12))
    }

    private static func describe(_ target: String) -> String {
        if target.hasPrefix("domain:") { return "\(target.dropFirst(7)) and subdomains" }
        if target.hasPrefix("full:") { return "Exact name · \(target.dropFirst(5))" }
        if target == "geosite:category-ru" { return "GeoSite group · category-ru" }
        if target == "protocol:bittorrent" { return "BitTorrent traffic" }
        return "Name contains · \(target)"
    }
}
