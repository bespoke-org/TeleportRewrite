import DaemonClient
import SwiftUI

struct DestinationPicker: View {
    let model: ConnectionModel
    let rowHeight: CGFloat
    @State private var browsing = false

    private var selectedID: String? {
        model.catalog.list?.selectedID(for: model.status, pendingChange: model.pendingChange)
    }

    private var isEnabled: Bool {
        guard model.pendingChange == nil, case .loaded(let list) = model.catalog,
            !list.nodes.isEmpty
        else { return false }
        return model.status.stage == .disconnected || model.status.isVPNConnected
            || model.status.isRecoveringVPN
    }

    private var title: String {
        switch model.catalog {
        case .loading(nil): return "Loading destinations…"
        case .unavailable: return "Destinations"
        case .failed(nil): return "Couldn’t load destinations"
        case .loaded(let list), .loading(let list?), .failed(let list?):
            guard !list.nodes.isEmpty else { return "No destinations" }
            guard let selectedID else { return "Destinations" }
            return list.nodes.first(where: { $0.id == selectedID })?.displayName(
                model.portals.names)
                ?? "Destination unavailable"
        }
    }

    var body: some View {
        Button {
            browsing.toggle()
        } label: {
            HStack {
                NodeName(text: title)
                Spacer()
                if model.pendingChange != nil || model.status.stage == .connecting
                    || model.status.stage == .disconnecting
                {
                    ProgressView().controlSize(.mini)
                } else if isEnabled {
                    Image(systemName: "chevron.up.chevron.down")
                        .font(.system(size: 10, weight: .semibold)).foregroundStyle(.secondary)
                }
            }.padding(.horizontal, 12)
        }
        .buttonStyle(.menuRow(height: rowHeight, foreground: isEnabled ? .primary : .secondary))
        .disabled(!isEnabled)
        .accessibilityLabel("Destination")
        .accessibilityValue(title)
        .accessibilityIdentifier("destinationMenu")
        .popover(isPresented: $browsing, arrowEdge: .trailing) {
            if let list = model.catalog.list {
                let groups = DestinationGroups(list, names: model.portals.names)
                DestinationMenu(
                    probes: list.probes, nodes: groups.standalone,
                    subscriptions: groups.subscriptions,
                    selectedID: selectedID, dismiss: { browsing = false }
                ) { id in
                    browsing = false
                    model.chooseDestination(id)
                }
            }
        }
        .transaction { $0.disablesAnimations = true }
        .onChange(of: isEnabled) { if !isEnabled { browsing = false } }
        .onChange(of: model.portals.list) { previous, _ in
            // The picker already loads its own catalog alongside the initial portal list.
            if previous != nil { model.portalsChanged() }
        }
        .onDisappear { browsing = false }
    }
}

struct DestinationGroups {
    struct Subscription: Identifiable {
        let id: String
        let name: String
        let nodes: [Destination]
    }

    let standalone: [Destination]
    let subscriptions: [Subscription]

    init(_ list: DestinationList, names: [String: String] = [:]) {
        var groups = Dictionary(grouping: list.nodes, by: { $0.source?.id })
        standalone = (groups.removeValue(forKey: nil) ?? []).map { node in
            var displayed = node
            displayed.name = node.displayName(names)
            return displayed
        }
        var defaults = [String: String]()
        for source in list.subscriptions { defaults[source.id] = source.defaultName }
        subscriptions = groups.compactMap { id, nodes -> Subscription? in
            guard let id else { return nil }
            let name =
                names[PortalSubscription.nameKey(id)] ?? defaults[id]
                ?? PortalSubscription.fallbackName(id)
            return Subscription(id: id, name: name, nodes: nodes)
        }.sorted {
            let order = $0.name.localizedStandardCompare($1.name)
            return order == .orderedSame ? $0.id < $1.id : order == .orderedAscending
        }
    }
}

extension Destination {
    var detailedName: String {
        [`protocol`, name, endpoint ?? id].compactMap { $0 }.joined(separator: " · ")
    }
}

private struct DestinationMenu: View {
    let probes: [String: ProbeResult]
    var title: String?
    let nodes: [Destination]
    var subscriptions: [DestinationGroups.Subscription] = []
    let selectedID: String?
    let dismiss: () -> Void
    let choose: (String) -> Void

    @FocusState private var focused: Bool
    @State private var expanded: DestinationGroups.Subscription?
    @State private var anchor = CGRect.zero
    private let rowHeight: CGFloat = 24

    private var showingSubscription: Binding<Bool> {
        Binding(get: { expanded != nil }, set: { if !$0 { expanded = nil } })
    }

    var body: some View {
        let mixed = !nodes.isEmpty && !subscriptions.isEmpty
        let count =
            nodes.count + subscriptions.count + (mixed ? 1 : 0) + (subscriptions.isEmpty ? 0 : 1)
        let names = Dictionary(grouping: nodes, by: \.name)
        VStack(spacing: 0) {
            if let title { heading(title) }
            ScrollViewReader { reader in
                ScrollView {
                    LazyVStack(spacing: 0) {
                        if mixed { heading("Standalone") }
                        ForEach(nodes) { node in
                            let duplicate = (names[node.name]?.count ?? 0) > 1
                            Button {
                                choose(node.id)
                            } label: {
                                row(
                                    duplicate ? node.detailedName : node.name,
                                    selected: node.id == selectedID,
                                    probe: probes[node.id]
                                )
                            }
                            .buttonStyle(.menuRow(height: rowHeight))
                            .onHover { if $0 { expanded = nil } }
                        }
                        if !subscriptions.isEmpty { heading("Subscriptions") }
                        ForEach(subscriptions) { source in
                            SubscriptionButton(
                                source: source, selectedID: selectedID,
                                active: expanded?.id == source.id, height: rowHeight
                            ) { rect in
                                anchor = rect
                                expanded = source
                            }
                        }
                    }
                }
                // An odd row count keeps both edges on whole rows when centering the selection.
                .frame(height: CGFloat(min(11, count)) * rowHeight)
                .onScrollPhaseChange { _, phase in
                    if phase.isScrolling { expanded = nil }
                }
                // Move one popover between rows. Separate popovers compete for dismissal on hover.
                .popover(
                    isPresented: showingSubscription, attachmentAnchor: .rect(.rect(anchor)),
                    arrowEdge: .trailing
                ) {
                    if let source = expanded {
                        DestinationMenu(
                            probes: probes, title: source.name, nodes: source.nodes,
                            selectedID: selectedID,
                            dismiss: { expanded = nil }, choose: selectFromSubscription
                        ).id(source.id)
                    }
                }
                .transaction { $0.disablesAnimations = true }
                .focusable()
                .focusEffectDisabled()
                .focused($focused)
                .onAppear {
                    focused = true
                    if let id = subscriptions.first(where: {
                        $0.nodes.contains { $0.id == selectedID }
                    })?.id ?? selectedID {
                        reader.scrollTo(id, anchor: .center)
                    }
                }
            }
        }
        .padding(4)
        .frame(width: 264)
        // The side popover has a wider corner curve than the menu bar window.
        .clipShape(.rect(cornerRadius: 20, style: .continuous).inset(by: 5))
        .font(.system(size: 13))
        .onExitCommand(perform: dismiss)
    }

    private func selectFromSubscription(_ id: String) {
        // Closing the parent first makes AppKit animate the child out independently.
        withAnimation(nil, completionCriteria: .removed) {
            expanded = nil
        } completion: {
            choose(id)
        }
    }

    private func heading(_ text: String) -> some View {
        Text(verbatim: text)
            .lineLimit(1)
            .font(.caption.weight(.semibold))
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, minHeight: rowHeight, alignment: .leading)
            .padding(.horizontal, 12)
    }

    private func row(_ label: String, selected: Bool, probe: ProbeResult?) -> some View {
        HStack(spacing: 8) {
            HStack(spacing: 8) {
                NodeName(text: label)
                if selected {
                    Image(systemName: "checkmark").font(.caption.weight(.semibold))
                        .fixedSize()
                        .accessibilityHidden(true)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            if let probe {
                MenuDetail(text: probe.label)
                    .fixedSize()
            }
        }
        .padding(.horizontal, 12)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

private struct NodeName: View {
    let text: String
    @Environment(\.isMenuRowHovered) private var hovered
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var textWidth: CGFloat = 0
    @State private var visibleWidth: CGFloat = 0

    var body: some View {
        let label = Text(verbatim: text)
        let overflow = max(0, textWidth - visibleWidth)
        let travel = hovered && !reduceMotion ? overflow : 0
        ViewThatFits(in: .horizontal) {
            label
            label.fixedSize()
                .onGeometryChange(for: CGFloat.self) {
                    $0.size.width
                } action: {
                    textWidth = $0
                }
                .frame(minWidth: 0, maxWidth: .infinity, alignment: .leading)
                .onGeometryChange(for: CGFloat.self) {
                    $0.size.width
                } action: {
                    visibleWidth = $0
                }
                .keyframeAnimator(initialValue: CGFloat.zero, trigger: travel) { view, offset in
                    view.offset(x: -offset)
                        .mask(Self.fade(left: offset, right: overflow - offset))
                } keyframes: { _ in
                    KeyframeTrack {
                        if travel > 0 {
                            let duration = travel / 62
                            LinearKeyframe(0, duration: 0.45)
                            LinearKeyframe(travel, duration: duration)
                            LinearKeyframe(travel, duration: 1)
                            LinearKeyframe(0, duration: duration)
                        } else {
                            MoveKeyframe(CGFloat.zero)
                        }
                    }
                }
                .help(reduceMotion ? text : "")
        }
        .lineLimit(1)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Text(verbatim: text))
    }

    private nonisolated static func fade(left: CGFloat, right: CGFloat) -> LinearGradient {
        func edge(_ hidden: CGFloat) -> Color {
            .black.opacity(1 - min(1, max(0, hidden / 12)))
        }
        return LinearGradient(
            stops: [
                .init(color: edge(left), location: 0),
                .init(color: .black, location: 0.1),
                .init(color: .black, location: 0.9),
                .init(color: edge(right), location: 1),
            ],
            startPoint: .leading, endPoint: .trailing
        )
    }
}

extension ProbeResult {
    var label: String {
        milliseconds.map { "\($0) ms" } ?? "Failed"
    }
}

private struct MenuDetail: View {
    let text: String
    @Environment(\.colorSchemeContrast) private var contrast

    var body: some View {
        Text(verbatim: text)
            .font(.system(size: 11))
            .monospacedDigit()
            .opacity(contrast == .increased ? 1 : 0.5)
    }
}

private struct SubscriptionButton: View {
    let source: DestinationGroups.Subscription
    let selectedID: String?
    let active: Bool
    let height: CGFloat
    let open: (CGRect) -> Void
    @State private var frame = CGRect.zero

    var body: some View {
        let selected = source.nodes.contains { $0.id == selectedID }
        Button {
            open(frame)
        } label: {
            HStack(spacing: 8) {
                Image(systemName: "chevron.left").font(.caption.weight(.semibold))
                    .frame(width: 12)
                    .foregroundStyle(.secondary)
                Text(verbatim: source.name).lineLimit(1)
                if selected { Image(systemName: "checkmark").font(.caption.weight(.semibold)) }
                Spacer(minLength: 0)
                MenuDetail(text: "\(source.nodes.count)")
            }.padding(.horizontal, 12)
        }
        .buttonStyle(.menuRow(height: height, active: active))
        .accessibilityAddTraits(selected ? .isSelected : [])
        .onGeometryChange(for: CGRect.self) {
            $0.frame(in: .scrollView)
        } action: {
            frame = $0
        }
        .onHover { if $0 { open(frame) } }
    }
}
