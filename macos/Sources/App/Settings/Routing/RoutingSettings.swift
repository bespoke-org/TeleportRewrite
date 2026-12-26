import DaemonClient
import SwiftUI

struct RoutingSettings: View {
    let store: PortalStore
    let selected: Bool
    let connection: ConnectionSnapshot?
    @State private var selection: Set<RuleSelection> = []
    @State private var addingRule = false
    @FocusState private var focused: Bool
    @Environment(\.scenePhase) private var scenePhase

    private var routing: RoutingStore { store.routing }

    private struct Refresh: Equatable {
        let catalogRevision: Int
        let connection: ConnectionSnapshot?
        let datapathWarnings: Int
    }

    var body: some View {
        Group {
            if let list = store.list, !list.capabilities.contains(.getRouting) {
                Text("Update Teleport’s background service to use TCP routing.")
            } else if let snapshot = routing.snapshot {
                pane(snapshot)
            } else if store.busy {
                ProgressView()
            } else {
                Button("Reload Routing") {
                    Task {
                        if store.list == nil { await store.load() } else { await routing.load() }
                    }
                }
            }
        }
        .frame(maxWidth: .infinity, minHeight: 422)
        .padding(20)
        .onChange(of: selected && scenePhase == .active, initial: true) { _, active in
            if active { Task { await store.load() } }
        }
        // A statistics timeout sends the same warning. Trust the routing snapshot instead.
        .task(
            id: Refresh(
                catalogRevision: store.catalogRevision, connection: connection,
                datapathWarnings: routing.datapathWarnings)
        ) {
            if selected && store.catalogRevision > 0
                && store.list?.capabilities.contains(.getRouting) != false
            {
                await routing.load()
            }
        }
        .onChange(of: selected) { if !selected { selection = [] } }
        .sheet(isPresented: $addingRule, onDismiss: focusAddedRule) {
            AddLocalRuleSheet(routing: routing) { rule in
                selection = [.local(rule)]
            }
        }
        .alert(
            "Routing",
            isPresented: Binding(
                get: { selected && !addingRule && routing.notice != nil },
                set: { if !$0 { routing.notice = nil } }
            )
        ) {
            Button("OK") {}
        } message: {
            Text(verbatim: routing.notice ?? "")
        }
    }

    private func focusAddedRule() {
        if !selection.isEmpty { focused = true }
    }

    private func emptyHint(canAdd: Bool, canChoose: Bool) -> String? {
        switch (canAdd, canChoose) {
        case (true, true): "Add a local rule or choose a provider."
        case (true, false): "Add a local rule with the + button."
        case (false, true): "Choose a provider below."
        case (false, false): nil
        }
    }

    private func pane(_ snapshot: Routing) -> some View {
        let options = ProviderOption.options(for: snapshot, list: store.list, names: store.names)
        let provider = options.first(where: \.selected)
        let picker = ProviderPicker(
            routing: routing, options: options, capabilities: snapshot.capabilities)
        let canAdd = snapshot.capabilities.contains(.addLocalRule)
        let busy = store.busy || routing.saving
        return VStack(alignment: .leading, spacing: 20) {
            VStack(alignment: .leading, spacing: 12) {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        Text("Rules").font(.headline)
                        if snapshot.unconfirmed == true {
                            Text("Active rules unconfirmed. Reconnect to apply saved rules.")
                                .font(.callout).foregroundStyle(.secondary)
                        }
                    }
                    .padding(.horizontal, 8)
                    .help(snapshot.unconfirmed == true ? RoutingStore.savedWarning : Route.scope)
                    RuleTable(
                        local: snapshot.localRules, source: provider?.id,
                        routing: routing, active: selected,
                        canList: snapshot.capabilities.contains(.listProviderRules),
                        selection: $selection, focus: $focused,
                        canAdd: canAdd && !busy,
                        emptyHint: emptyHint(
                            canAdd: canAdd, canChoose: provider == nil && picker.canChooseProvider),
                        canRemove: !busy && snapshot.capabilities.contains(.removeLocalRules),
                        add: {
                            selection = []
                            addingRule = true
                        },
                        remove: { rules in
                            Task { await routing.update(.remove(rules)) }
                        })
                }
                picker.disabled(busy)
            }
            if snapshot.sourcesOmitted == true {
                Text("Too many provider sets to display. Only the selected set is shown.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            if snapshot.capabilities.contains(.checkDomain) {
                DomainChecker(
                    store: store, connection: connection,
                    provider: provider, active: selected && !busy)
            }
        }
        .onChange(of: provider?.id) {
            selection = selection.filter { $0.localRule != nil }
        }
        .onChange(of: snapshot.localRules) {
            let saved = Set(snapshot.localRules)
            selection = selection.filter { $0.localRule.map(saved.contains) ?? true }
        }
    }
}

extension Route {
    nonisolated var title: String {
        switch self {
        case .selectedProxy: "Selected Proxy"
        case .direct: "Direct"
        case .block: "Block"
        }
    }

    static let scope =
        "New TCP connections use rule changes immediately. Existing connections may keep their route."

    static let directWarning =
        "Direct exposes your IP. VPN Kill Switch overrides Direct."
}

extension View {
    func routingRowStyle() -> some View {
        self.padding(.leading, 12).padding(.trailing, 8)
            .frame(height: 40)
            .background(.primary.opacity(0.045), in: .rect(cornerRadius: 10))
    }
}
