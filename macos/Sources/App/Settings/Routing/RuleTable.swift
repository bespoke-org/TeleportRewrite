import DaemonClient
import SwiftUI

private func ruleCount(_ count: Int) -> String {
    count == 1 ? "1 rule" : "\(count.formatted()) rules"
}

struct RuleTable: View {
    let local: [LocalRule]
    let source: RoutingSource?
    let routing: RoutingStore
    let active: Bool
    let capabilities: Set<PortalCapability>
    let busy: Bool
    @Binding var selection: Set<RuleSelection>
    let focus: FocusState<Bool>.Binding
    let canChooseProvider: Bool
    let add: () -> Void
    let remove: ([LocalRule]) -> Void

    @State private var sortOrder: [KeyPathComparator<RuleRows.Row>] = []
    @State private var loaded: (source: RoutingSource, rules: [ProviderRule]?)?

    private var canList: Bool { capabilities.contains(.listProviderRules) }
    private var canAdd: Bool { capabilities.contains(.addLocalRule) && !busy }

    private var provider: [ProviderRule] {
        guard canList, loaded?.source == source else { return [] }
        return loaded?.rules ?? []
    }

    private var status: String? {
        guard let source else { return nil }
        guard canList else { return "Provider rules unavailable" }
        guard loaded?.source == source else { return "Loading provider rules…" }
        return loaded?.rules == nil ? "Couldn’t load provider rules. Reopen Routing to retry." : nil
    }

    var body: some View {
        let rows = RuleRows(local: local, provider: provider, sort: sortOrder.first)
        let selected = selection.localRules
        VStack(alignment: .leading, spacing: 0) {
            RulesList(
                rows: rows, selection: $selection, sortOrder: $sortOrder, focus: focus,
                active: active, source: source
            )
            .overlay {
                if rows.count == 0 && status == nil {
                    VStack(spacing: 4) {
                        Image(systemName: "arrow.triangle.branch")
                            .font(.system(size: 28, weight: .medium))
                            .foregroundStyle(.secondary)
                            .accessibilityHidden(true)
                            .padding(.bottom, 4)
                        Text("No Rules Yet").font(.headline)
                        Text(
                            "Choose which websites use your proxy,\nconnect directly, or stay blocked."
                        )
                        .font(.callout)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                        if capabilities.contains(.addLocalRule) {
                            Button("Add Rule", systemImage: "plus", action: add)
                                .labelStyle(.titleAndIcon)
                                .buttonStyle(.glass)
                                .buttonBorderShape(.capsule)
                                .controlSize(.regular)
                                .disabled(!canAdd)
                                .help("Add a local rule")
                                .padding(.top, 8)
                        } else if canChooseProvider {
                            Text("Choose a provider below.")
                                .font(.callout).foregroundStyle(.secondary)
                        }
                    }
                    .multilineTextAlignment(.center)
                    .padding(.top, 28)  // Center below the table header.
                }
            }
            Divider()
            HStack(spacing: 0) {
                Button(action: add) {
                    Image(systemName: "plus").frame(width: 28, height: 24).contentShape(Rectangle())
                }
                .disabled(!canAdd).help("Add a local rule").accessibilityLabel("Add Local Rule")
                Divider().frame(height: 12)
                Button {
                    if !selected.isEmpty { remove(selected) }
                } label: {
                    Image(systemName: "minus").frame(width: 28, height: 24).contentShape(
                        Rectangle())
                }
                .disabled(selected.isEmpty || busy || !capabilities.contains(.removeLocalRules))
                .help(
                    selected.count > 1
                        ? "Remove \(selected.count) selected local rules"
                        : "Remove the selected local rule"
                )
                .accessibilityLabel("Remove Selected Local Rules")
                Spacer()
                if status != nil || rows.count > 0 {
                    Text(status ?? ruleCount(rows.count)).font(.callout).foregroundStyle(.secondary)
                        .padding(.trailing, 12)
                }
            }
            .buttonStyle(.borderless)
            .padding(.leading, 4)
        }
        .background { if !selection.isEmpty { OutsideClick { selection = [] } } }
        .background(.primary.opacity(0.045))
        .clipShape(.rect(cornerRadius: 8))
        .task(id: active && canList ? source : nil) {
            guard active, canList, let source else {
                loaded = nil
                return
            }
            let rules = try? await routing.rules(for: source)
            guard !Task.isCancelled else { return }
            loaded = (source, rules)
        }
    }
}

// Keep pointer movement from re-sorting the full provider list.
private struct RulesList: View {
    let rows: RuleRows
    @Binding var selection: Set<RuleSelection>
    @Binding var sortOrder: [KeyPathComparator<RuleRows.Row>]
    let focus: FocusState<Bool>.Binding
    let active: Bool
    let source: RoutingSource?
    @State private var hovered: RuleSelection?
    @State private var scrollerStyle = NSScroller.preferredScrollerStyle

    // At the fixed settings width, Target has 254 pt before a persistent scrollbar.
    private var targetWidth: CGFloat {
        let gutter = NSScroller.scrollerWidth(for: .regular, scrollerStyle: scrollerStyle)
        return scrollerStyle == .legacy ? 254 - gutter : 254
    }

    var body: some View {
        Table(of: RuleRows.Row.self, selection: $selection, sortOrder: $sortOrder) {
            // Capture the current IDs so SwiftUI refreshes existing cells when only hover changes.
            TableColumn("Target", value: \.target) { [hovered, selection] row in
                ScrollingLabel(
                    text: row.target,
                    active: active && (hovered == row.id || selection.contains(row.id)),
                    hint: row.asciiHint
                )
                .font(.system(size: 12, design: .monospaced))
                .accessibilityLabel(row.description)
            }.width(targetWidth)
            TableColumn("Route", value: \.route).width(100)
            TableColumn("Source", value: \.source) { row in
                Text(row.source).foregroundStyle(.secondary)
            }.width(60)
        } rows: {
            ForEach(rows.items) { row in
                TableRow(row).onHover { inside in
                    if inside {
                        hovered = row.id
                    } else if hovered == row.id {
                        hovered = nil
                    }
                }
            }
        }
        .onReceive(
            NotificationCenter.default.publisher(
                for: NSScroller.preferredScrollerStyleDidChangeNotification)
        ) { _ in
            scrollerStyle = NSScroller.preferredScrollerStyle
        }
        .onChange(of: source) { hovered = nil }
        .onChange(of: active) { if !active { hovered = nil } }
        .accessibilityLabel("Rules")
        .focused(focus)
        .alternatingRowBackgrounds(.disabled)
        .scrollContentBackground(.hidden)
        // Header and top inset (28 + 5 pt), then 8½ rows at 24 pt to hint at scrolling.
        .frame(height: 237)
        .background {
            RuleTableGlass(
                index: selection.count == 1 ? rows.index(of: selection.first) : nil,
                count: rows.count)
        }
    }
}
