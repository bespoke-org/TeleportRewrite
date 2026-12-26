import DaemonClient
import SwiftUI

struct DomainChecker: View {
    let store: PortalStore
    private var routing: RoutingStore { store.routing }
    let connection: ConnectionSnapshot?
    let provider: ProviderOption?
    let active: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @FocusState private var searching: Bool
    @State private var query = ""
    @State private var result: (check: Check, decision: RouteDecision)?
    @State private var failure: String?
    @State private var refreshedFor: String?

    private struct Check: Equatable {
        let domain: String
        let connection: ConnectionSnapshot?
        let snapshot: Routing?

        var mode: RunMode { connection?.mode == .proxy ? .proxy : .tun }

        var help: String {
            let name = mode == .proxy ? "local proxy" : "VPN"
            return """
                Predict the \(name) route for HTTPS over TCP/443 with a visible hostname, without a DNS lookup. \
                Teleport checks active rules when connected and saved rules otherwise.
                """
        }
    }

    var body: some View {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        let check = Check(
            domain: active ? trimmed : "", connection: connection, snapshot: routing.snapshot)
        return
            VStack(alignment: .leading, spacing: 8) {
                Text("Route Check").font(.headline).padding(.horizontal, 8)
                domainField(for: check)
            }
            .help(check.help)
            .onChange(of: query) { refreshedFor = nil }
            .task(id: check) {
                failure = nil
                // Keep the capsule only during the typing debounce, never across policy changes.
                if check.domain.isEmpty || result?.check.connection != check.connection
                    || result?.check.snapshot != check.snapshot
                {
                    result = nil
                }
                guard !check.domain.isEmpty else { return }
                do {
                    try await Task.sleep(for: .milliseconds(200))
                    guard !Task.isCancelled else { return }
                    result = nil
                    guard let name = RuleDraft.domain(check.domain) else {
                        failure = "Enter a domain like example.com."
                        return
                    }
                    let decision = try await routing.check(name, mode: check.mode)
                    guard !Task.isCancelled else { return }
                    result = (check, decision)
                    // Another client can switch providers between opening Routing and this check.
                    if let source = decision.source, source != provider?.id, refreshedFor != name {
                        refreshedFor = name
                        Task { await store.load() }
                    }
                } catch {
                    guard !Task.isCancelled else { return }
                    result = nil
                    let problem = error as? DaemonFailure
                    if problem?.isRoutingNotApplied == true {
                        failure = RoutingStore.savedWarning
                    } else if problem?.isRoutingBusy == true {
                        failure = RoutingStore.busyMessage
                    } else if problem?.code == .invalidRequest {
                        failure = "Enter a domain like example.com."
                    } else {
                        failure = "Couldn’t check this domain. Try again."
                    }
                }
            }
    }

    private func domainField(for check: Check) -> some View {
        HStack(spacing: 8) {
            Image(systemName: "globe").foregroundStyle(.secondary)
            TextField("example.com", text: $query)
                .accessibilityLabel("Check route for a domain")
                .font(.system(size: 12, design: .monospaced))
                .textFieldStyle(.plain).focused($searching).autocorrectionDisabled()
            if let result {
                let decision = result.decision
                let detail =
                    result.check == check
                    ? decision.detail(provider: decision.providerName(matching: provider))
                    : "Previous result for \(result.check.domain). Checking the new domain."
                ZStack(alignment: .trailing) {
                    Label(decision.title, systemImage: decision.symbol)
                        .font(.callout.weight(.medium)).fixedSize()
                        .id(decision.title)
                        .transition(.push(from: .bottom))
                }
                .padding(.horizontal, 10).frame(height: 24)
                .clipShape(.capsule)
                .background {
                    Capsule().fill(decision.tint.opacity(0.35))
                        .glassEffect(.regular, in: .capsule)
                }
                .transition(.scale(scale: 0.9, anchor: .trailing).combined(with: .opacity))
                .help(detail).accessibilityHint(detail)
            } else if let failure {
                Image(systemName: "exclamationmark.triangle")
                    .foregroundStyle(.secondary).help(failure).accessibilityLabel(failure)
            }
        }
        .animation(reduceMotion ? nil : .smooth(duration: 0.2), value: result?.decision.title)
        .routingRowStyle()
        .background { if searching { OutsideClick { searching = false } } }
    }
}

extension RouteDecision {
    var title: String {
        origin == .dependsOnIP ? "Depends on IP" : route?.title ?? "Unknown"
    }

    fileprivate var tint: Color {
        switch route {
        case .direct: .green
        case .block: .red
        case .selectedProxy: .blue
        case nil: .clear
        }
    }

    var symbol: String {
        switch route {
        case .direct: "arrow.up.right"
        case .block: "nosign"
        case .selectedProxy: "lock"
        case nil: "questionmark.circle"
        }
    }

    func providerName(matching provider: ProviderOption?) -> String? {
        guard let provider, provider.available, provider.id == source else { return nil }
        return provider.name
    }

    func detail(provider: String?) -> String {
        let name = provider ?? "Provider"
        let changed = overrides != nil && overrides != (protected ? .direct : route)
        var parts: [String] = []
        if protected { parts.append("Kill Switch replaces Direct") }
        switch origin {
        case .default: parts.append("Default route")
        case .xray:
            parts.append(
                "Active Xray rules for HTTPS over TCP/443. Xray doesn’t identify the matching rule."
            )
        case .dependsOnIP:
            return "The route depends on the destination IP address. Teleport doesn’t look it up."
        case .unknown:
            if route == nil {
                return "Teleport couldn’t predict the HTTPS route from this hostname."
            }
            parts.append("All possible matches use this route.")
        case .local:
            if let overrides, changed {
                parts.append("Overrides \(name)’s \(overrides.title) rule")
            } else {
                parts.append("Local")
            }
        case .provider: parts.append(name)
        }
        if let matched { parts.append(matched) }
        return parts.joined(separator: " · ")
    }
}
